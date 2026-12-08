from nexus.tools import ToolContext
from nexus.tools.patch import run as patch_tool


async def test_patch_result_carries_a_numbered_unified_diff_per_file(tmp_path):
    ctx = ToolContext(tmp_path)
    (tmp_path / "keep.py").write_text("one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n")
    (tmp_path / "old.txt").write_text("a\nb\n")
    (tmp_path / "gone.txt").write_text("x\n")
    patch = (
        "*** Begin Patch\n"
        "*** Add File: new.txt\n+hello\n"
        "*** Update File: keep.py\n@@ seven\n-eight\n+EIGHT\n"
        "*** Update File: old.txt\n*** Move to: moved.txt\n@@\n a\n-b\n+c\n"
        "*** Delete File: gone.txt\n"
        "*** End Patch"
    )
    out = await patch_tool({"patch": patch}, ctx)
    assert out.splitlines()[0] == "added new.txt (1 lines)"
    diff = out.diff.splitlines()
    assert diff[:4] == ["diff --git a/new.txt b/new.txt", "--- /dev/null", "+++ b/new.txt", "@@ -0,0 +1 @@"]
    assert "diff --git a/keep.py b/keep.py" in diff
    assert "@@ -5,6 +5,6 @@" in diff  # real file line numbers, as the edit tool's diff
    assert "diff --git a/old.txt b/moved.txt" in diff
    assert "diff --git a/gone.txt b/gone.txt" in diff and "+++ /dev/null" in diff
    assert not any(line.startswith("***") for line in diff)  # the patch scaffolding is not diff text
