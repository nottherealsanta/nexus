"""Run a list of calls against the Python Core: argv is the repository, stdin JSON `[[op, args], ...]`."""
import asyncio
import json
import sys
from pathlib import Path

from nexus import content_search, files, git_history, git_ops, git_patch, worktree_merge, worktrees

ROOT = Path(sys.argv[1])


async def call(op, a):
    r = ROOT
    match op:
        case "list_directory": return await files.list_directory(r, a[0])
        case "git_status": return await files.git_status(r)
        case "git_diff": return await files.git_diff(r, a[0])
        case "read_file": return files.read_file(r, a[0])
        case "write_file": return files.write_file(r, *a)
        case "mutate_path": return files.mutate_path(r, *a)
        case "paths_exist": return files.paths_exist(r, a[0])
        case "search": return await files.search_files(r, a[0], a[1], include_directories=a[2])
        case "grep":
            o = a[1]
            return await content_search.search(r, a[0], **o)
        case "stat_any": return files.stat_any(str(r / a[0]))
        case "list_any": return files.list_any(str(r / a[0]))
        case "read_any": return files.read_any(str(r / a[0]))
        case "status": return await git_ops.status(r, r)
        case "diff": return await git_ops.diff(r, r, a[0])
        case "index": return await git_ops.index(r, r, a[0], a[1])
        case "action": return await git_ops.action(r, r, a[0], value=a[1], fields=a[2])
        case "discard": return await git_ops.discard(r, r, a[0])
        case "file": return await git_ops.file(r, r, a[0], a[1])
        case "patch": return await git_patch.patch(r, r, a[0])
        case "log": return await git_history.log(r, r, path=a[0], limit=a[1])
        case "commit": return await git_history.commit(r, r, a[0])
        case "commit_diff": return await git_history.commit_diff(r, r, a[0], a[1])
        case "blame": return await git_history.blame(r, r, a[0])
        case "stash": return await git_history.stash(r, r)
        case "listing": return await worktrees.listing(r, fresh=True)
        case "review": return await worktree_merge.review(r, r.parent / "linked")
    raise AssertionError(op)


async def main():
    results = []
    for op, args in json.load(sys.stdin):
        try:
            results.append({"ok": await call(op, args)})
        except Exception as exc:  # the error text and code are part of the contract
            results.append({"error": str(exc), "code": getattr(exc, "code", None)})
    print(json.dumps(results))


asyncio.run(main())
