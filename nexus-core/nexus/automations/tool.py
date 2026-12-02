"""The `automation` control tool: an agent lists, reads, creates and changes automations (plan 56).

`create`, `update`, `resume` and `run` always wait for the user's approval, in every session and whatever the rules
or grants say (`ASKING_ACTIONS`; enforced in `Runtime._approve`). The approval shows the call's arguments, so the user
reads the whole file before it is written.
"""
from __future__ import annotations

import json
from datetime import datetime
from typing import TYPE_CHECKING, Any

from . import files

if TYPE_CHECKING:
    from .service import AutomationService

NAME = "automation"
ACTIONS = ("list", "get", "create", "update", "delete", "pause", "resume", "run")
ASKING_ACTIONS = frozenset({"create", "update", "resume", "run"})

FORMAT = (
    "The file is Markdown: YAML frontmatter, then the prompt each run sends. Fields: `description`; exactly one of "
    "`every` (30m, 6h, 1d) or `cron` (five fields, local time); `directory` (global automations only: an absolute "
    "folder the runs work in); `agent`, `model`, `effort`; `run_in` (checkout | worktree, default checkout); `enabled`; "
    "`condition` (optional): `mcp` (server/tool), `args`, then either `match` (a JSONPath such as $.issues[*]), with "
    "optional `where` (such as @.priority in ['high'] and @.status != 'done') and `key` (such as @.id), or `check` (plain "
    "words, judged by a small model; optional `check_model`); `repeat` (new | always | \"cooldown 6h\", default new: "
    "once per new key); `batch` (one | each | auto, default one); `limits` {steps, minutes, tokens}; `notify` (agent | "
    "failures | off, default agent: the run's agent decides when to notify the user with its `notify` tool; failures "
    "adds a notification when a run or check fails; off: none). In the body, "
    "{{matches}}, {{count}}, {{name}} and {{fired_at}} are filled in. Runs use allow permission."
)


def definition() -> dict[str, Any]:
    return {
        "name": NAME,
        "description": (
            "Manage Nexus automations: scheduled checks that start an agent session only when a condition holds. "
            "`list` and `get` read them; `create` and `update` write a whole file; `delete`, `pause`, `resume`; `run` "
            "checks one now. Creating, updating, resuming and running always wait for the user's approval, which shows "
            "them the file. " + FORMAT
        ),
        "parameters": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": list(ACTIONS)},
                "name": {"type": "string", "description": "The automation's name (lowercase, digits, - or _); the file is <name>.md"},
                "scope": {"type": "string", "enum": ["project", "global"],
                          "description": "project (default): this session's project; global: ~/.nexus/automations"},
                "content": {"type": "string", "description": "create/update: the whole automation file"},
            },
            "required": ["action"],
            "additionalProperties": False,
        },
    }


NOTIFY = "notify"
NOTIFY_LEVELS = ("info", "warning", "error")
MAX_NOTIFY_CHARS = 500
MAX_NOTIFY_TITLE_CHARS = 80
MAX_NOTIFICATIONS_PER_RUN = 5


def notify_definition() -> dict[str, Any]:
    """The tool an automation's run session has (and nothing else has): tell the user what the run found or did."""
    return {
        "name": NOTIFY,
        "description": (
            "Notify the user from this automation run. Nobody is watching this session: it was started by an "
            "automation and leaves the user's session list once it finishes, so a notification is how the user learns "
            "what you found or did. Notify when something deserves their attention (a result they asked for, "
            "something they must do, a problem you could not solve); do not notify when there is nothing to report. "
            f"One or two sentences; opening the notification opens this session. At most {MAX_NOTIFICATIONS_PER_RUN} "
            "per run."
        ),
        "parameters": {
            "type": "object",
            "properties": {
                "message": {"type": "string", "description": f"What the user should know (at most {MAX_NOTIFY_CHARS} characters)"},
                "title": {"type": "string", "description": "A short title; default: the automation's name"},
                "level": {"type": "string", "enum": list(NOTIFY_LEVELS),
                          "description": "info (default), warning (needs a look) or error (something failed)"},
            },
            "required": ["message"],
            "additionalProperties": False,
        },
    }


def _when(stamp: float | None) -> str:
    return datetime.fromtimestamp(stamp).astimezone().isoformat(timespec="minutes") if stamp else "not scheduled"


def _line(item: dict[str, Any]) -> str:
    if item.get("error"):
        return f"- {item['id']} ({item['scope']}): error: {item['error']}"
    state = "paused" if item["paused"] else ("disabled in its file" if not item["enabled"] else f"next {_when(item['next_due'])}")
    condition = f"; condition {item['condition']['summary']}" if item.get("condition") else "; no condition"
    last = item.get("last")
    tail = f"; last {last['status']}" + (f" ({last['reason']})" if last and last.get("reason") else "") if last else ""
    return f"- {item['id']} ({item['scope']}, {item['schedule']}, {state}{condition}{tail})"


def _resolve(service: AutomationService, args: dict[str, Any], project_id: str) -> tuple[str, str, str]:
    scope = args.get("scope") or "project"
    if scope not in ("project", "global"):
        raise ValueError("scope must be project or global")
    name = files.check_name(args.get("name"))
    return scope, name, files.automation_id(scope, project_id, name)


async def run(service: AutomationService, args: dict[str, Any], *, project_id: str) -> str:
    """The tool's result text; raises ValueError/KeyError/FileExistsError/RuntimeError with a reason."""
    action = args.get("action")
    if action not in ACTIONS:
        raise ValueError(f"action must be one of: {', '.join(ACTIONS)}")
    if action == "list":
        items = service.listing(project_id)
        return "\n".join(_line(item) for item in items) if items else "No automations in this project or globally."
    scope, name, ident = _resolve(service, args, project_id)
    if action in ("create", "update"):
        detail = service.write(scope, name, args.get("content"), project_id if scope == "project" else None,
                               create=action == "create")
        return f"{'Created' if action == 'create' else 'Updated'} {detail['id']} at {detail['path']}.\n{_line(detail)}"
    if action == "get":
        detail = service.detail(ident)
        recent = "\n".join(f"  {_when(f['started'])}: {f['status']}" + (f" ({f['reason']})" if f["reason"] else "")
                           + (f" sessions {', '.join(f['sessions'])}" if f["sessions"] else "")
                           for f in detail["firings"][:10]) or "  none yet"
        return f"{_line(detail)}\nFile {detail['path']}:\n{detail['content']}\nRecent checks:\n{recent}"
    if action == "delete":
        service.delete(ident)
        return f"Deleted {ident}; its run sessions stay."
    if action in ("pause", "resume"):
        return _line(service.set_paused(ident, action == "pause"))
    firing = await service.run_now(ident)
    return json.dumps({k: firing.get(k) for k in ("status", "reason", "sessions")})
