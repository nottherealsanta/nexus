"""Automation files: Markdown with frontmatter, from `<project>/.nexus/automations/*.md` and `<home>/automations/*.md`.

The file name is the automation's name (`ticket-triage.md` is `ticket-triage`). Its id is `<project id>:<name>` for a
project file and `global:<name>` for a global one. The body is the prompt each run sends; see docs/automations.md for
every field. A file that fails to parse is reported with its error and never fires.
"""
from __future__ import annotations

import hashlib
import json
import re
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import yaml

from ..paths import home
from .condition import ConditionError, Selector
from .schedule import Schedule, parse_duration

PROJECT_DIR = Path(".nexus") / "automations"
MAX_FILE_BYTES = 128 * 1024
MAX_PROMPT_MATCH_CHARS = 60_000
_NAME = re.compile(r"[a-z0-9][a-z0-9_-]{0,63}\Z")
_FIELDS = {"description", "every", "cron", "directory", "agent", "model", "effort", "run_in", "enabled", "condition",
           "repeat", "batch", "limits", "notify"}
_CONDITION_FIELDS = {"mcp", "args", "match", "where", "key", "check", "check_model"}
_LIMIT_FIELDS = {"steps", "minutes", "tokens"}
RUN_IN = ("checkout", "worktree")
BATCH = ("one", "each", "auto")
# agent: only what the run's agent sends with `notify`; failures: also Nexus's own notice when a run or check fails;
# off: neither (the run has no `notify` tool).
NOTIFY = ("agent", "failures", "off")
DEFAULT_LIMITS = {"steps": 200, "minutes": 60, "tokens": 0}  # tokens 0: no token cap


def global_dir() -> Path:
    return home() / "automations"


def project_dir(project_path: str | Path) -> Path:
    return Path(project_path) / PROJECT_DIR


def check_name(name: object) -> str:
    if not isinstance(name, str) or not _NAME.fullmatch(name):
        raise ValueError("an automation name is lowercase letters, digits, '-' or '_' (at most 64), such as ticket-triage")
    return name


@dataclass(frozen=True, slots=True)
class Condition:
    server: str
    tool: str
    args: dict[str, Any]
    selector: Selector | None = None  # deterministic
    check: str | None = None  # natural language
    check_model: str | None = None
    raw: dict[str, Any] = field(default_factory=dict)

    @property
    def kind(self) -> str:
        return "check" if self.check else "match"

    def fingerprint(self) -> str:
        return hashlib.sha256(json.dumps(self.raw, sort_keys=True, default=str).encode()).hexdigest()[:16]

    def describe(self) -> str:
        test = f"check: {self.check}" if self.check else self.raw.get("match", "")
        if self.raw.get("where"):
            test += f" where {self.raw['where']}"
        return f"{self.server}/{self.tool} {test}".strip()


@dataclass(frozen=True, slots=True)
class Repeat:
    mode: str  # new | always | cooldown
    cooldown: int = 0

    @classmethod
    def parse(cls, value: object) -> Repeat:
        if value is None or value == "new":
            return cls("new")
        if value == "always":
            return cls("always")
        if isinstance(value, dict) and set(value) == {"cooldown"}:
            return cls("cooldown", parse_duration(value["cooldown"]))
        if isinstance(value, str) and value.startswith("cooldown"):
            return cls("cooldown", parse_duration(value[len("cooldown"):].strip(" :")))
        raise ValueError("repeat must be new, always or \"cooldown 6h\"")

    def describe(self) -> str:
        if self.mode == "cooldown":
            return f"cooldown {self.cooldown}s"
        return self.mode


@dataclass(frozen=True, slots=True)
class Automation:
    id: str
    name: str
    scope: str  # project | global
    project_id: str | None
    path: str
    directory: str  # where runs work (a project file: its project path)
    description: str
    schedule: Schedule
    prompt: str
    agent: str | None = None
    model: str | None = None
    effort: str | None = None
    run_in: str = "checkout"
    enabled: bool = True
    condition: Condition | None = None
    repeat: Repeat = Repeat("new")
    batch: str = "one"
    limits: dict[str, int] = field(default_factory=lambda: dict(DEFAULT_LIMITS))
    notify: str = "agent"

    def summary(self) -> dict[str, Any]:
        return {
            "id": self.id, "name": self.name, "scope": self.scope, "project_id": self.project_id, "path": self.path,
            "directory": self.directory, "description": self.description, "schedule": self.schedule.describe(),
            "agent": self.agent, "model": self.model, "run_in": self.run_in, "enabled": self.enabled,
            "condition": ({"kind": self.condition.kind, "summary": self.condition.describe(),
                           "mcp": f"{self.condition.server}/{self.condition.tool}"} if self.condition else None),
            "repeat": self.repeat.describe(), "batch": self.batch, "limits": dict(self.limits),
            "notify": self.notify,
        }


@dataclass(frozen=True, slots=True)
class Problem:
    id: str
    name: str
    scope: str
    project_id: str | None
    path: str
    error: str

    def summary(self) -> dict[str, Any]:
        return {"id": self.id, "name": self.name, "scope": self.scope, "project_id": self.project_id,
                "path": self.path, "error": self.error}


def automation_id(scope: str, project_id: str | None, name: str) -> str:
    return f"{project_id}:{name}" if scope == "project" else f"global:{name}"


def split_frontmatter(text: str) -> tuple[dict[str, Any], str]:
    match = re.match(r"---\n(.*?)\n---\n?(.*)\Z", text.replace("\r\n", "\n"), re.DOTALL)
    if not match:
        raise ValueError("missing frontmatter (--- ... ---)")
    meta: Any = yaml.safe_load(match.group(1)) or {}
    if not isinstance(meta, dict):
        raise ValueError("frontmatter must be a mapping")  # noqa: TRY004 - a content error, reported like the others
    return meta, match.group(2).strip()


def _condition(value: object) -> Condition | None:
    if value is None:
        return None
    if not isinstance(value, dict):
        raise ValueError("condition must be a mapping with mcp and match (or check)")  # noqa: TRY004 - a content error, reported like the others
    unknown = set(value) - _CONDITION_FIELDS
    if unknown:
        raise ValueError(f"unknown condition keys: {', '.join(sorted(unknown))}; allowed: {', '.join(sorted(_CONDITION_FIELDS))}")
    target = value.get("mcp")
    if not isinstance(target, str) or "/" not in target.strip("/"):
        raise ValueError("condition.mcp must name an MCP tool as server/tool")
    server, _, tool = target.partition("/")
    args = value.get("args") or {}
    if not isinstance(args, dict):
        raise ValueError("condition.args must be a mapping")  # noqa: TRY004 - a content error, reported like the others
    check = value.get("check")
    has_match = value.get("match") is not None
    if check is not None and (not isinstance(check, str) or not check.strip()):
        raise ValueError("condition.check must be a sentence saying when the condition holds")
    if bool(check) == has_match:
        raise ValueError("a condition needs exactly one of match (a fixed test) or check (plain words)")
    if check and (value.get("where") is not None or value.get("key") is not None):
        raise ValueError("where and key belong to a match condition; a check returns its own keys")
    check_model = value.get("check_model")
    if check_model is not None and (not isinstance(check_model, str) or "/" not in check_model):
        raise ValueError("condition.check_model must be a provider/model ref")
    selector = None
    if has_match:
        try:
            selector = Selector.parse(value["match"], value.get("where"), value.get("key"))
        except ConditionError as exc:
            raise ValueError(f"condition: {exc}") from None
    return Condition(server.strip(), tool.strip(), dict(args), selector, check.strip() if check else None,
                     check_model, raw=json.loads(json.dumps(value, default=str)))


def _limits(value: object) -> dict[str, int]:
    limits = dict(DEFAULT_LIMITS)
    if value is None:
        return limits
    if not isinstance(value, dict):
        raise ValueError("limits must be a mapping of steps, minutes and tokens")  # noqa: TRY004 - a content error, reported like the others
    unknown = set(value) - _LIMIT_FIELDS
    if unknown:
        raise ValueError(f"unknown limits: {', '.join(sorted(unknown))}; allowed: steps, minutes, tokens")
    bounds = {"steps": (1, 500), "minutes": (1, 24 * 60), "tokens": (0, 10**10)}
    for key, number in value.items():
        low, high = bounds[key]
        if isinstance(number, bool) or not isinstance(number, int) or not low <= number <= high:
            raise ValueError(f"limits.{key} must be an integer from {low} to {high}")
        limits[key] = number
    return limits


def parse_text(text: str, *, name: str, scope: str, project_id: str | None, project_path: str | None,
               path: str) -> Automation:
    """One automation from file text; raises ValueError with a one-line reason."""
    check_name(name)
    if len(text.encode()) > MAX_FILE_BYTES:
        raise ValueError("file is too large")
    meta, prompt = split_frontmatter(text)
    unknown = set(meta) - _FIELDS
    if unknown:
        raise ValueError(f"unknown frontmatter keys: {', '.join(sorted(unknown))}; allowed: {', '.join(sorted(_FIELDS))}")
    if not prompt:
        raise ValueError("the body (the prompt each run sends) is empty")
    schedule = Schedule.parse(meta.get("every"), meta.get("cron"))
    if scope == "global":
        directory = meta.get("directory")
        if not isinstance(directory, str) or not directory.strip():
            raise ValueError("a global automation needs directory: the folder its runs work in")
        resolved = Path(directory).expanduser()
        if not resolved.is_absolute():
            raise ValueError("directory must be an absolute path (or start with ~)")
        directory = str(resolved)
    else:
        if meta.get("directory") is not None:
            raise ValueError("directory is for global automations; a project automation runs in its project")
        directory = str(project_path)
    for key in ("description", "agent", "model", "effort"):
        if meta.get(key) is not None and not isinstance(meta[key], str):
            raise ValueError(f"{key} must be a string")
    run_in = meta.get("run_in", "checkout")
    if run_in not in RUN_IN:
        raise ValueError("run_in must be checkout or worktree")
    batch = meta.get("batch", "one")
    if batch not in BATCH:
        raise ValueError("batch must be one, each or auto")
    notify = meta.get("notify", "agent")
    if notify is False:  # YAML reads a bare `off` as false
        notify = "off"
    if notify not in NOTIFY:
        raise ValueError("notify must be agent, failures or off")
    enabled = meta.get("enabled", True)
    if not isinstance(enabled, bool):
        raise ValueError("enabled must be true or false")  # noqa: TRY004 - a content error, reported like the others
    condition = _condition(meta.get("condition"))
    return Automation(
        id=automation_id(scope, project_id, name), name=name, scope=scope, project_id=project_id, path=path,
        directory=directory, description=(meta.get("description") or "").strip(), schedule=schedule, prompt=prompt,
        agent=meta.get("agent"), model=meta.get("model"), effort=meta.get("effort"), run_in=run_in, enabled=enabled,
        condition=condition, repeat=Repeat.parse(meta.get("repeat")), batch=batch, limits=_limits(meta.get("limits")),
        notify=notify,
    )


def parse_file(path: Path, *, scope: str, project_id: str | None, project_path: str | None) -> Automation:
    raw = path.read_bytes()
    if len(raw) > MAX_FILE_BYTES:
        raise ValueError("file is too large")
    return parse_text(raw.decode("utf-8"), name=path.stem, scope=scope, project_id=project_id,
                      project_path=project_path, path=str(path))


@dataclass
class Found:
    automations: dict[str, Automation] = field(default_factory=dict)
    problems: dict[str, Problem] = field(default_factory=dict)


def folders(projects: list[tuple[str, str]]) -> list[tuple[str, str | None, str | None, Path]]:
    """`(scope, project id, project path, folder)` for the global folder and every project's."""
    out: list[tuple[str, str | None, str | None, Path]] = [("global", None, None, global_dir())]
    out += [("project", pid, ppath, project_dir(ppath)) for pid, ppath in projects]
    return out


def stamps(projects: list[tuple[str, str]]) -> tuple[Any, ...]:
    """Changes when any automation file is added, removed or edited."""
    out: list[tuple[str, int, int]] = []
    for _, _, _, folder in folders(projects):
        try:
            for path in sorted(folder.glob("*.md")):
                stat = path.stat()
                out.append((str(path), stat.st_mtime_ns, stat.st_size))
        except OSError:
            continue
    return tuple(out)


def load(projects: list[tuple[str, str]]) -> Found:
    found = Found()
    for scope, pid, ppath, folder in folders(projects):
        if not folder.is_dir():
            continue
        for path in sorted(folder.glob("*.md")):
            ident = automation_id(scope, pid, path.stem)
            try:
                automation = parse_file(path, scope=scope, project_id=pid, project_path=ppath)
            except (OSError, ValueError, UnicodeDecodeError, yaml.YAMLError) as exc:
                found.problems[ident] = Problem(ident, path.stem, scope, pid, str(path),
                                                str(exc).splitlines()[0] if str(exc) else type(exc).__name__)
                continue
            found.automations[automation.id] = automation
    return found


def in_automation_folder(path: str | Path, project_paths: list[str]) -> bool:
    """Whether `path` (absolute) is inside the global automations folder or a project's."""
    target = Path(path).expanduser()
    try:
        target = target.resolve()
    except OSError:
        pass
    roots = [global_dir(), *(project_dir(p) for p in project_paths)]
    for root in roots:
        try:
            resolved = root.resolve()
        except OSError:
            resolved = root
        if target == resolved or resolved in target.parents:
            return True
    return False


def render_prompt(automation: Automation, matches: list[dict[str, Any]], fired_at: str) -> str:
    """The run's first message: the body with placeholders filled; matches are fenced as untrusted data."""
    from ..mcp.bridge import fence

    block = ""
    if matches:
        payload = json.dumps([m.get("value", m) for m in matches], indent=2, ensure_ascii=False, default=str)
        server = f"{automation.condition.server}/{automation.condition.tool}" if automation.condition else "condition"
        block = fence(payload, server=server, kind="automation-matches", limit=MAX_PROMPT_MATCH_CHARS)
    body = automation.prompt
    replacements = {"{{count}}": str(len(matches)), "{{name}}": automation.name, "{{fired_at}}": fired_at}
    for placeholder, value in replacements.items():
        body = body.replace(placeholder, value)
    if "{{matches}}" in body:
        body = body.replace("{{matches}}", block or "(no matches)")
    elif block:
        body = f"{body}\n\n{block}"
    return body
