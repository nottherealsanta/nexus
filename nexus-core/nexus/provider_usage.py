"""Usage for every connected provider (PLAN K11).

Each signed-in account gets a row: `{id, base, label, source, plan, windows, notes, error}`. Providers that expose plan
limits are asked for them concurrently; the rest say so in `notes` and still appear beside the others. A window is
`{label, used_percent, resets_at (epoch seconds or None), period_seconds, kind, detail}` where `kind` is
`five_hour`, `weekly`, `monthly` or `other` (per-model side quotas are `other`).

Limit sources, re-implemented from old Nexus `host_support/provider_usage.py` over the credentials `auth.json`
already holds:

* `codex`: `GET chatgpt.com/backend-api/wham/usage` with the ChatGPT headers. `rate_limit.primary_window` and
  `secondary_window` (and every `additional_rate_limits[]` entry) carry `used_percent`, `reset_at` and
  `limit_window_seconds`.
* `copilot`: `GET api.github.com/copilot_internal/user` with the stored GitHub token. `quota_snapshots` give a
  monthly `percent_remaining` per quota, reset at `quota_reset_date_utc`.
* `opencode`: `GET opencode.ai/zen/go/v1/usage` with the stored API key. `usage.rolling`, `weekly` and `monthly`
  carry a used percent and a reset time.
* `grok`: `GET cli-chat-proxy.grok.com/v1/billing?format=credits` and `GET …/v1/settings` with the proxy headers.
  The billing config gives the credit percent and period; settings give the subscription name when it can be read.
* `claude`: the Claude Code account's OAuth usage endpoint, with an interactive CLI `/usage` fallback.
* `opendesign`: `GET amr-api.open-design.ai/api/v1/workspaces/current` and then
  `GET …/workspaces/{id}/billing/preflight` with the stored control key. `codingPlan.windows[]` carry used/limit
  credits, duration and reset time. Without a control key the row asks the user to sign in with Open Design.

Only signed-in providers are asked, each bounded in time and size. A failure is that row's `error` (a short reason,
never a credential). Providers with no plan-limit source (OpenAI, Groq, NVIDIA) get a row with no windows
and a note; their per-request token usage is in the session ledger.
"""
from __future__ import annotations

import asyncio
import calendar
import copy
import hashlib
import json
import math
import re
import time
from collections.abc import Callable, Mapping
from datetime import UTC, datetime, timedelta
from decimal import Decimal, InvalidOperation
from email.utils import parsedate_to_datetime
from typing import Any
from urllib.parse import quote
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

import httpx

from .claude_usage import ExpiredCredentials, interactive_usage, oauth_credentials
from .llmhub import accounts
from .llmhub.auth import SIGN_INS, AuthError, sign_in_for
from .llmhub.auth.claude import child_env, cli_path, cli_version
from .llmhub.auth.claude import status as claude_status
from .llmhub.providers import PROVIDERS

CODEX_URL = "https://chatgpt.com/backend-api/wham/usage"
CODEX_RESET_CREDITS_URL = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits"
CLAUDE_URL = "https://api.anthropic.com/api/oauth/usage"
CLAUDE_OAUTH_URL = CLAUDE_URL + "?cedar_ember=1"
# Claude lists limit resets only for a recent CLI version; used when no installed CLI reports one.
CLAUDE_CLI_VERSION = "2.1.339"
DASHBOARD_URLS = {
    "codex": "https://chatgpt.com/settings/usage?tab=overview",
    "claude": "https://claude.ai/settings/usage",
    "copilot": "https://github.com/settings/copilot",
    "opencode": "https://opencode.ai/auth",
    "opendesign": "https://open-design.ai/cloud",
}
MAX_RESET_EXPIRIES = 8
COPILOT_URL = "https://api.github.com/copilot_internal/user"
OPENCODE_URL = "https://opencode.ai/zen/go/v1/usage"
OPENDESIGN_API_BASE = "https://amr-api.open-design.ai"
OPENDESIGN_USER_AGENT = "open-design-cli/1.0.0"
OPENDESIGN_NO_CONTROL_NOTE = (
    "Sign in with Open Design (Providers → OpenDesign) to see plan limits; an API key alone cannot read them."
)
OPENDESIGN_NO_PLAN_NOTE = "No Coding Plan on this workspace."
XAI_BILLING_URL = "https://cli-chat-proxy.grok.com/v1/billing?format=credits"
XAI_SETTINGS_URL = "https://cli-chat-proxy.grok.com/v1/settings"
LABELS = {pid: info.label for pid, info in PROVIDERS.items() if pid != "mock"} | {"agy": "ACP · Antigravity"}
SOURCES = {
    "codex": "chatgpt.com · wham/usage",
    "claude": "Claude OAuth · api/oauth/usage",
    "grok": "cli-chat-proxy.grok.com · v1/billing",
    "copilot": "api.github.com · copilot_internal/user",
    "opencode": "opencode.ai · zen/go/v1/usage",
    "opendesign": "amr-api.open-design.ai · billing/preflight",
    "agy": "agy · /usage (external worker, off by default)",
}
NO_LIMITS_NOTE = "Plan limits are not exposed here; token usage is in the session totals."
MAX_BODY = 512 * 1024
MAX_WINDOWS = 16
FIVE_HOURS, WEEK = 18_000, 604_800
ROW_TIMEOUT = 40.0
CLAUDE_USAGE_TIMEOUT = 30.0


class UsageError(Exception):
    """A short, user-facing reason a provider's usage could not be read."""


def _text(value: Any, limit: int = 160) -> str:
    return str(value)[:limit] if value not in (None, "") else ""


def _number(value: Any) -> float | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, str):
        try:
            value = float(value)
        except ValueError:
            return None
    return float(value) if isinstance(value, (int, float)) and math.isfinite(value) else None


def _percent(value: Any) -> float | None:
    number = _number(value)
    return None if number is None else max(0.0, min(number, 100.0))


def _epoch(value: Any) -> int | None:
    """Epoch seconds from seconds, milliseconds or an ISO-8601 string."""
    number = _number(value)
    if number is not None:
        number = number / 1000 if number > 1e11 else number
        return int(number) if number > 0 else None
    if isinstance(value, str) and value:
        try:
            return int(datetime.fromisoformat(value).timestamp())
        except ValueError:
            return None
    return None


def window_kind(seconds: int | None) -> str:
    if seconds is None:
        return "other"
    return ("five_hour" if seconds <= FIVE_HOURS * 1.1 else "weekly" if seconds <= WEEK * 1.1
            else "monthly" if seconds <= 31 * 86_400 else "other")


def window_label(seconds: Any) -> str:
    """`18000` -> `5-hour`; `604800` -> `Weekly`."""
    value = _number(seconds)
    if value is None or value <= 0:
        return "Limit"
    if value == WEEK:
        return "Weekly"
    if value % 86_400 == 0:
        days = int(value // 86_400)
        return "Daily" if days == 1 else f"{days}-day"
    if value % 3600 == 0:
        return f"{int(value // 3600)}-hour"
    return f"{max(1, round(value / 60))}-minute"


def month_before(resets_at: int | None) -> int | None:
    """Seconds in the calendar month that ends at `resets_at` (UTC)."""
    if resets_at is None:
        return None
    end = datetime.fromtimestamp(resets_at, UTC)
    year, month = (end.year, end.month - 1) if end.month > 1 else (end.year - 1, 12)
    start = end.replace(year=year, month=month, day=min(end.day, calendar.monthrange(year, month)[1]))
    return int((end - start).total_seconds())


def _window(label: str, used: float | None, resets_at: int | None, *, period: float | None = None,
            kind: str | None = None, detail: str = "") -> dict[str, Any]:
    seconds = int(period) if period is not None and math.isfinite(period) and period > 0 else None
    return {"label": _text(label, 80) or "Limit", "used_percent": used, "resets_at": resets_at,
            "period_seconds": seconds, "kind": kind or window_kind(seconds), "detail": _text(detail)}


def parse_codex(data: Mapping[str, Any]) -> dict[str, Any]:
    windows: list[dict[str, Any]] = []

    def add(limits: Any, prefix: str = "", kind: str | None = None) -> None:
        if not isinstance(limits, Mapping):
            return
        for key in ("primary_window", "secondary_window"):
            item = limits.get(key)
            if isinstance(item, Mapping):
                seconds = _number(item.get("limit_window_seconds"))
                windows.append(_window(prefix + window_label(seconds), _percent(item.get("used_percent")),
                                       _epoch(item.get("reset_at")), period=seconds, kind=kind))

    add(data.get("rate_limit"))
    monthly = codex_individual_limit(data)
    if monthly is not None:
        windows.append(monthly)
    extra = data.get("additional_rate_limits")
    for item in extra[:8] if isinstance(extra, list) else ():
        if isinstance(item, Mapping):
            name = _text(item.get("limit_name") or item.get("metered_feature"), 60)
            add(item.get("rate_limit"), f"{name} " if name else "", kind="other")  # side quotas never gate the provider
    add(data.get("code_review_rate_limit"), "Code review ", kind="other")
    return {"plan": _text(data.get("plan_type"), 40).title(), "windows": windows[:MAX_WINDOWS], "notes": []}


def _reset_credits(expires: list[int]) -> dict[str, Any]:
    return {"available": len(expires), "expires_at": sorted(expires)}


def parse_codex_reset_credits(data: Mapping[str, Any], now: float | None = None) -> dict[str, Any] | None:
    credits = data.get("credits")
    if not isinstance(credits, list):
        return None
    now = time.time() if now is None else now
    expires: list[int] = []
    for item in credits:
        if not isinstance(item, Mapping) or item.get("status") != "available":
            continue
        end = _epoch(item.get("expires_at"))
        if end is not None and end <= now:
            continue
        if end is not None:
            expires.append(end)
        else:
            expires.append(0)
    live = [e for e in expires if e]
    return {"available": len(expires), "expires_at": sorted(live)}


def parse_claude_reset_credits(data: Any, now: float | None = None) -> dict[str, Any] | None:
    if not isinstance(data, Mapping) or data.get("eligible") is not True:
        return None
    grants = data.get("grants")
    if not isinstance(grants, list) or len(grants) > 200:
        return None
    now = time.time() if now is None else now
    available, expires = 0, []
    for grant in grants:
        # Claude leaves `paused` out of some grants; the CLI reads that as not paused.
        if not isinstance(grant, Mapping) or grant.get("paused") not in (None, False):
            continue
        left = grant.get("resets_left")
        total = grant.get("resets_total")
        if type(left) is not int or left < 0 or (total is not None and (type(total) is not int or total < left)):
            continue
        start, end = _epoch(grant.get("starts_at")), _epoch(grant.get("ends_at"))
        if any(grant.get(k) is not None and v is None for k, v in (("starts_at", start), ("ends_at", end))):
            continue
        if left <= 0 or (start is not None and start > now) or (end is not None and end <= now):
            continue
        if available + left > 50:
            return None
        available += int(left)
        if end is not None:
            expires.extend([end] * min(int(left), MAX_RESET_EXPIRIES))
    return {"available": available, "expires_at": sorted(expires)[:MAX_RESET_EXPIRIES]} if available else None


def codex_individual_limit(data: Mapping[str, Any]) -> dict[str, Any] | None:
    for parent in (data, data.get("rate_limit"), _first(data, ("spend_control", "spendControl"))):
        if not isinstance(parent, Mapping):
            continue
        item = _first(parent, ("individual_limit", "individualLimit"))
        if not isinstance(item, Mapping):
            continue
        limit, used = _number(item.get("limit")), _number(item.get("used"))
        if limit is None or limit <= 0:
            continue
        percent = _percent(_first(item, ("used_percent", "usedPercent")))
        remaining = _percent(_first(item, ("remaining_percent", "remainingPercent")))
        if percent is None and remaining is not None:
            percent = 100 - remaining
        if percent is None and used is not None and used >= 0:
            percent = _percent(used / limit * 100)
        reset = _epoch(_first(item, ("reset_at", "resets_at", "resetsAt")))
        detail = f"{used:,.2f} of {limit:,.2f} credits used" if used is not None and used >= 0 else f"{limit:,.2f} credit limit"
        return _window("Monthly credits", percent, reset, period=month_before(reset), kind="monthly", detail=detail)
    return None


def parse_codex_monthly(data: Mapping[str, Any]) -> dict[str, Any] | None:
    cap = data.get("effective_monthly_limit")
    if not isinstance(cap, Mapping):
        raise UsageError("monthly spend controls did not report a limit")
    if str(cap.get("enforcement_mode", "")).casefold() in ("none", "off", "disabled", "no_limit"):
        return None
    window = codex_individual_limit({"individual_limit": {
        "limit": cap.get("limit"), "used": data.get("current_month_usage")}})
    if window is None:
        raise UsageError("monthly spend controls reported an unreadable limit")
    return window


_COPILOT_QUOTAS = (("premium_interactions", "Premium requests"), ("chat", "Chat"), ("completions", "Completions"))


def parse_copilot(data: Mapping[str, Any]) -> dict[str, Any]:
    snapshots = data.get("quota_snapshots")
    snapshots = snapshots if isinstance(snapshots, Mapping) else {}
    resets_at = _epoch(data.get("quota_reset_date_utc") or data.get("quota_reset_date"))
    windows: list[dict[str, Any]] = []
    notes: list[str] = []
    for key, label in _COPILOT_QUOTAS:
        item = snapshots.get(key)
        if not isinstance(item, Mapping):
            continue
        if item.get("unlimited") is True:
            notes.append(f"{label}: unlimited")
            continue
        remaining_percent = _percent(item.get("percent_remaining"))
        entitlement, remaining = _number(item.get("entitlement")), _number(item.get("remaining"))
        if remaining_percent is None and entitlement and remaining is not None:
            remaining_percent = _percent(remaining / entitlement * 100)
        detail = f"{remaining:,.0f} of {entitlement:,.0f} left" if entitlement and remaining is not None else ""
        if over := _number(item.get("overage_count")):
            detail = f"{detail} · {over:,.0f} over quota".lstrip(" ·")
        used = None if remaining_percent is None else round(100 - remaining_percent, 2)
        windows.append(_window(f"{label} (monthly)", used, resets_at, period=month_before(resets_at),
                               kind="monthly", detail=detail))
    credits = _number((snapshots.get("premium_interactions") or {}).get("credits_used")
                      if isinstance(snapshots.get("premium_interactions"), Mapping) else None)
    if data.get("token_based_billing") is True and credits is not None:
        notes.append(f"AI credits used this period: {credits:,.0f}")
    return {"plan": _text(data.get("copilot_plan"), 40).title(), "windows": windows, "notes": notes}


_GO_WINDOWS = (("rolling", "5-hour"), ("weekly", "Weekly"), ("monthly", "Monthly"))
_GO_PERCENT = ("usagePercent", "usedPercent", "percentUsed", "percent", "usage_percent", "used_percent")
_GO_RESET_IN = ("resetInSec", "resetInSeconds", "reset_in_sec", "resetsInSec")
_GO_RESET_AT = ("resetAt", "resetsAt", "reset_at", "resets_at")


def _first(item: Mapping[str, Any], keys: tuple[str, ...]) -> Any:
    return next((item[key] for key in keys if item.get(key) is not None), None)


def parse_opencode(data: Mapping[str, Any], now: float | None = None) -> dict[str, Any]:
    usage = data.get("usage")
    if not isinstance(usage, Mapping):
        raise UsageError("the OpenCode usage response had no usage")
    now = time.time() if now is None else now
    windows: list[dict[str, Any]] = []
    for key, label in _GO_WINDOWS:
        item = usage.get(key)
        if not isinstance(item, Mapping):
            continue
        used = _percent(_first(item, _GO_PERCENT))
        if used is None and (limit := _number(item.get("limit"))):
            used = _percent((_number(item.get("used")) or 0) / limit * 100)
        reset_in = _number(_first(item, _GO_RESET_IN))
        resets_at = int(now + reset_in) if reset_in is not None and reset_in >= 0 else _epoch(_first(item, _GO_RESET_AT))
        period = {"rolling": FIVE_HOURS, "weekly": WEEK}.get(key) or month_before(resets_at)
        kind = {"rolling": "five_hour", "weekly": "weekly", "monthly": "monthly"}[key]
        windows.append(_window(label, used, resets_at, period=period, kind=kind))
    if not windows:
        raise UsageError("the OpenCode usage response had no windows")
    return {"plan": "", "windows": windows, "notes": []}


def _opendesign_decimal(value: Any) -> Decimal | None:
    if value is None or isinstance(value, bool):
        return None
    try:
        number = Decimal(str(value).strip())
    except (InvalidOperation, ValueError):
        return None
    return number if number.is_finite() else None


def _opendesign_kind(seconds: int | None) -> str:
    if seconds == FIVE_HOURS:
        return "five_hour"
    if seconds == WEEK:
        return "weekly"
    if seconds is not None and 28 * 86_400 <= seconds <= 31 * 86_400:
        return "monthly"
    return "other"


def _opendesign_label(seconds: int | None) -> str:
    return {"five_hour": "5-hour", "weekly": "Weekly", "monthly": "Monthly"}.get(
        _opendesign_kind(seconds)) or window_label(seconds)


def parse_opendesign(data: Mapping[str, Any]) -> dict[str, Any]:
    plan = data.get("codingPlan")
    if not isinstance(plan, Mapping):
        return {"plan": "", "windows": [], "notes": [OPENDESIGN_NO_PLAN_NOTE]}
    tier = plan.get("tier")
    title = _text(tier, 40).title() if isinstance(tier, str) else ""
    windows: list[dict[str, Any]] = []
    raw = plan.get("windows")
    if plan.get("eligible") is not False and isinstance(raw, list):
        for item in raw[:MAX_WINDOWS]:
            if not isinstance(item, Mapping):
                continue
            limit = _opendesign_decimal(item.get("limitCredits"))
            if limit is None or limit <= 0:
                continue
            used = _opendesign_decimal(item.get("usedCredits"))
            percent = None if used is None else _percent(round(float(used / limit * 100), 2))
            duration = _number(item.get("durationSeconds"))
            seconds = int(duration) if duration is not None and duration > 0 else None
            windows.append(_window(_opendesign_label(seconds), percent, _epoch(item.get("resetsAt")),
                                   period=seconds, kind=_opendesign_kind(seconds)))
    notes = [] if windows else [OPENDESIGN_NO_PLAN_NOTE]
    return {"plan": title, "windows": windows[:MAX_WINDOWS], "notes": notes}


def _period_label(seconds: int | None) -> str:
    if seconds is None:
        return "Credits"
    days = seconds / 86_400
    return "Weekly" if 6.5 <= days <= 7.5 else "Monthly" if 27.5 <= days <= 31.5 else "Credits"


def parse_xai(data: Mapping[str, Any], plan: str = "", now: float | None = None) -> dict[str, Any]:
    config = data.get("config")
    if not isinstance(config, Mapping):
        raise UsageError("the xAI billing response had no config")
    now = time.time() if now is None else now
    current = config.get("currentPeriod") if isinstance(config.get("currentPeriod"), Mapping) else {}
    end = _epoch(current.get("end"))
    # Never mix the current period's end with the billing period's start.
    start = _epoch(current.get("start")) if end is not None else _epoch(config.get("billingPeriodStart"))
    end = end if end is not None else _epoch(config.get("billingPeriodEnd"))
    period = end - start if start is not None and end is not None and start < end and start <= now else None
    used = _percent(config.get("creditUsagePercent"))
    detail = ""
    if used is None:
        cap, spent = config.get("onDemandCap"), config.get("onDemandUsed")
        cap = _number(cap.get("val")) if isinstance(cap, Mapping) else None
        spent = _number(spent.get("val")) if isinstance(spent, Mapping) else None
        if cap and spent is not None:
            used = _percent(spent / cap * 100)
        elif end is not None and cap is None and spent is None:
            used, detail = 0.0, "xAI omits a zero usage percent"
    if used is None and end is None:
        raise UsageError("the xAI billing response had no usage or period")
    windows = [_window(_period_label(period), used, end, detail=detail, period=period)]
    notes: list[str] = []
    balance = config.get("prepaidBalance")
    if isinstance(balance, Mapping):
        cents = 0.0 if "val" not in balance else _number(balance.get("val"))
        if cents is not None and cents >= 0:
            notes.append(f"Prepaid credits: ${cents / 100:,.2f}")
    return {"plan": _text(plan or config.get("subscriptionTier") or data.get("subscriptionTier") or "SuperGrok", 40),
            "windows": windows, "notes": notes}


_CLAUDE_USAGE = re.compile(
    r"^\s*(?P<label>[A-Za-z][^:\n]{0,79}):\s*(?P<used>\d{1,3}(?:\.\d+)?)%\s+used(?:\s*·\s*(?P<reset>[^\n]{1,120}))?\s*$")
_CLAUDE_RESET = re.compile(
    r"(?:(?P<month>[A-Z][a-z]{2})\s+(?P<day>\d{1,2})(?:,\s*(?P<year>\d{4}))?\s+at\s+)?"
    r"(?P<hour>\d{1,2})(?::(?P<minute>\d{2}))?\s*(?P<half>am|pm)\s*\((?P<zone>[A-Za-z0-9_+\-/]{1,64})\)",
    re.IGNORECASE)
_MONTHS = {name: index for index, name in enumerate(calendar.month_abbr) if name}


def claude_label(label: str) -> str:
    """`Current session` -> `5-hour session`; `Current week (Sonnet only)` -> `Weekly (Sonnet only)`."""
    lowered = label.casefold()
    if lowered.startswith("current session"):
        return "5-hour session" + label[len("current session"):]
    if lowered.startswith("current week"):
        return "Weekly" + label[len("current week"):]
    return label


def claude_reset_at(text: str, now: float | None = None) -> int | None:
    """`Oct 15 at 8:30pm (Asia/Calcutta)` or `12pm (Asia/Calcutta)` -> epoch seconds.

    The CLI omits the year (and the date for a reset later today), so the earliest matching moment no more than a
    day in the past is chosen.
    """
    match = _CLAUDE_RESET.fullmatch(text.strip())
    if match is None:
        return None
    try:
        zone = ZoneInfo(match["zone"])
    except (ZoneInfoNotFoundError, ValueError):
        return None
    hour = int(match["hour"]) % 12 + (12 if match["half"].lower() == "pm" else 0)
    minute = int(match["minute"] or 0)
    if minute > 59:
        return None
    now = time.time() if now is None else now
    local_now = datetime.fromtimestamp(now, zone)
    candidates: list[datetime] = []
    try:
        if match["month"]:
            month = _MONTHS.get(match["month"].title())
            if month is None:
                return None
            years = [int(match["year"])] if match["year"] else [local_now.year - 1, local_now.year, local_now.year + 1]
            for year in years:
                try:
                    candidates.append(datetime(year, month, int(match["day"]), hour, minute, tzinfo=zone))
                except ValueError:
                    continue
        else:
            today = local_now.replace(hour=hour, minute=minute, second=0, microsecond=0)
            candidates = [today, today + timedelta(days=1)]
    except ValueError:
        return None
    # A dated reset may be slightly stale (a day of slack); a bare time is the next one.
    floor = now - 86_400 if match["month"] else now
    future = sorted(int(moment.timestamp()) for moment in candidates if moment.timestamp() >= floor)
    return future[0] if future else None


def parse_claude(text: str, now: float | None = None) -> dict[str, Any]:
    lines = text.splitlines()[:200]
    normalized = []
    for index, line in enumerate(lines):
        if not re.fullmatch(r"\s*Current (?:session|week)(?:\s*\([^:\n]+\))?\s*", line, re.IGNORECASE):
            normalized.append(line)
            continue
        following = []
        for candidate in lines[index + 1:index + 13]:
            if re.search(r"Current (?:session|week)|Usage credits|Usage insights", candidate, re.IGNORECASE):
                break
            following.append(candidate)
        block = " ".join(candidate.strip() for candidate in following)
        percent = re.search(r"(\d{1,3}(?:\.\d+)?)%\s+used", block)
        if percent:
            reset = next((re.search(r"[Rr]esets\s+(.+)", candidate.strip()) for candidate in following
                          if re.search(r"[Rr]esets\s+", candidate)), None)
            normalized.append(f"{line.strip()}: {percent[1]}% used" + (f" · resets {reset[1].strip()}" if reset else ""))
    windows: list[dict[str, Any]] = []
    for line in normalized:
        match = _CLAUDE_USAGE.match(line)
        if match is None:
            continue
        if not re.fullmatch(r"Current (?:session|week)(?:\s*\([^:]+\))?", match["label"].strip(), re.IGNORECASE):
            continue
        label = claude_label(match["label"].strip())
        reset = (match["reset"] or "").strip().removeprefix("resets ").strip()
        period = FIVE_HOURS if label.casefold().startswith("5-hour") else WEEK if label.casefold().startswith("weekly") else None
        kind = ("five_hour" if label.casefold().startswith("5-hour")
                else "weekly" if label.casefold() in ("weekly", "weekly (all models)") else "other")
        resets_at = claude_reset_at(reset, now)
        windows.append(_window(label, _percent(match["used"]), resets_at, period=period, kind=kind,
                               detail="" if resets_at else reset))
        if len(windows) >= MAX_WINDOWS:
            break
    heading = next((i for i in range(len(lines) - 1, -1, -1) if lines[i].strip() == "Usage credits"), None)
    if heading is not None:
        for line in lines[heading + 1:heading + 7]:
            match = re.fullmatch(r"\s*\$([\d,]+(?:\.\d+)?)\s*/\s*\$([\d,]+(?:\.\d+)?)\s+spent(?:\s*·\s*Resets[^\n]*)?\s*", line)
            if match:
                used, cap = (_number(v.replace(",", "")) for v in match.groups())
                if used is not None and cap is not None and cap > 0:
                    windows.append(_window("Spend limit", _percent(used / cap * 100), None, kind="monthly",
                                           detail=f"USD {used:,.2f} of {cap:,.2f}"))
                break
    if not windows:
        raise UsageError("the Claude CLI reported no recognizable subscription usage")
    return {"plan": "", "windows": windows, "notes": []}


async def _get(client: httpx.AsyncClient, url: str, headers: Mapping[str, str]) -> Mapping[str, Any]:
    response = await client.get(url, headers=dict(headers), follow_redirects=False)
    if response.status_code in (401, 403):
        raise UsageError(f"HTTP {response.status_code}: sign in again in Settings")
    if response.status_code != 200:
        raise UsageError(f"HTTP {response.status_code} from the usage endpoint")
    if len(response.content) > MAX_BODY:
        raise UsageError("the usage response was too large")
    try:
        value = response.json()
    except ValueError:
        raise UsageError("the usage response was not JSON") from None
    if not isinstance(value, Mapping):
        raise UsageError("the usage response had an unexpected shape")
    return value


async def _codex(client: httpx.AsyncClient, pid: str = "codex") -> dict[str, Any]:
    headers = await _auth(pid).headers()
    headers = {**headers, "accept": "application/json"}
    data = await _get(client, CODEX_URL, headers)
    result = parse_codex(data)
    result["reset_credits"] = None
    try:
        async with asyncio.timeout(4):
            result["reset_credits"] = parse_codex_reset_credits(await _get(client, CODEX_RESET_CREDITS_URL, headers))
    except (UsageError, httpx.HTTPError, TimeoutError):
        pass
    account = next((v for k, v in headers.items() if k.lower() == "chatgpt-account-id"), "")
    response_account = data.get("account_id")
    if not account or (response_account and response_account != account):
        return result
    base = f"https://chatgpt.com/backend-api/accounts/{quote(account, safe='')}"
    spend = _first(data, ("spend_control", "spendControl"))
    if isinstance(spend, Mapping) and codex_individual_limit(data) is None:
        try:
            async with asyncio.timeout(4):
                monthly = parse_codex_monthly(await _get(client, base + "/spend-controls/current-user/monthly-usage", headers))
            if monthly is not None:
                result["windows"] = [monthly, *result["windows"]][:MAX_WINDOWS]
        except (UsageError, httpx.HTTPError, TimeoutError):
            pass
    return result


async def _copilot(client: httpx.AsyncClient, pid: str = "copilot") -> dict[str, Any]:
    headers = await _auth(pid).headers()
    return parse_copilot(await _get(client, COPILOT_URL, {
        "authorization": headers["authorization"], "accept": "application/json",
        "user-agent": headers.get("user-agent", "nexus/0.10")}))


async def _opencode(client: httpx.AsyncClient, pid: str = "opencode") -> dict[str, Any]:
    headers = await _auth(pid).headers()
    return parse_opencode(await _get(client, OPENCODE_URL, {**headers, "accept": "application/json"}))


async def _opendesign_get(client: httpx.AsyncClient, url: str, control_key: str) -> Mapping[str, Any]:
    headers = {"authorization": f"Bearer {control_key}", "user-agent": OPENDESIGN_USER_AGENT,
               "content-type": "application/json", "accept": "application/json"}
    response = await client.get(url, headers=headers, follow_redirects=False)
    if response.status_code in (401, 403):
        raise UsageError(
            f"OpenDesign rejected the control key (HTTP {response.status_code}); sign in with Open Design again")
    if response.status_code != 200:
        raise UsageError(f"HTTP {response.status_code} from the OpenDesign usage endpoint")
    if len(response.content) > MAX_BODY:
        raise UsageError("the OpenDesign usage response was too large")
    try:
        value = response.json()
    except ValueError:
        raise UsageError("the OpenDesign usage response was not JSON") from None
    if not isinstance(value, Mapping):
        raise UsageError("the OpenDesign usage response had an unexpected shape")
    return value


async def _opendesign(client: httpx.AsyncClient, pid: str = "opendesign") -> dict[str, Any]:
    auth = _auth(pid)
    getter = getattr(auth, "control_key", None)
    if callable(getter):
        control_key = getter()
    else:
        store = getattr(auth, "store", None)
        provider = getattr(auth, "provider", "opendesign")
        entry = store.read(provider) if store is not None else None
        control_key = (entry or {}).get("control_key")
    if not isinstance(control_key, str) or not control_key:
        return {"plan": "", "windows": [], "notes": [OPENDESIGN_NO_CONTROL_NOTE]}
    workspace = await _opendesign_get(client, f"{OPENDESIGN_API_BASE}/api/v1/workspaces/current", control_key)
    workspace_id = workspace.get("workspaceId") or workspace.get("activeWorkspaceId")
    if not isinstance(workspace_id, str) or not workspace_id:
        raise UsageError("the OpenDesign workspace response had no workspace id")
    preflight = await _opendesign_get(
        client, f"{OPENDESIGN_API_BASE}/api/v1/workspaces/{quote(workspace_id, safe='')}/billing/preflight",
        control_key)
    return parse_opendesign(preflight)


async def _xai_plan(client: httpx.AsyncClient, headers: Mapping[str, str]) -> str:
    """`SuperGrok`/`SuperGrok Lite`/`SuperGrok Heavy` from settings; `""` on any failure."""
    try:
        async with asyncio.timeout(3.0):
            settings = await _get(client, XAI_SETTINGS_URL, headers)
    except (UsageError, TimeoutError):
        return ""
    return _text(settings.get("subscription_tier_display"), 40)


async def _grok(client: httpx.AsyncClient, pid: str = "grok") -> dict[str, Any]:
    headers = await _auth(pid).headers()
    headers = {**headers, "accept": "application/json"}
    billing, plan = await asyncio.gather(_get(client, XAI_BILLING_URL, headers), _xai_plan(client, headers),
                                         return_exceptions=True)
    if isinstance(billing, BaseException):
        raise billing
    return parse_xai(billing, plan if isinstance(plan, str) else "")


def parse_claude_oauth(data: Mapping[str, Any], plan: str = "") -> dict[str, Any]:
    windows = []
    for key, item in data.items():
        if key != "five_hour" and not key.startswith("seven_day"):
            continue
        if not isinstance(item, Mapping) or key == "seven_day_breakdown":
            continue
        if key != "five_hour" and _percent(item.get("utilization")) is None:
            continue
        label = "5-hour session" if key == "five_hour" else "Weekly" + (
            " (" + key[len("seven_day_"):].replace("_", " ").title() + ")" if key != "seven_day" else "")
        windows.append(_window(label, _percent(item.get("utilization")), _epoch(item.get("resets_at")),
                               period=FIVE_HOURS if key == "five_hour" else WEEK,
                               kind="five_hour" if key == "five_hour" else "weekly" if key == "seven_day" else "other"))
    notes = []
    extra = data.get("extra_usage")
    if isinstance(extra, Mapping) and extra.get("is_enabled") is True:
        cap, used = _number(extra.get("monthly_limit")), _number(extra.get("used_credits"))
        percent = _percent(extra.get("utilization"))
        if percent is None and cap is not None and cap > 0 and used is not None and used >= 0:
            percent = _percent(used / cap * 100)
        currency = _text(extra.get("currency") or "USD", 8).upper()
        detail = f"{currency} {used / 100:,.2f} of {cap / 100:,.2f}" if cap is not None and used is not None else ""
        if cap is not None and cap > 0:
            label = "Spend limit" if not windows or plan.casefold() == "enterprise" else "Monthly extra usage"
            windows.append(_window(label, percent, None, kind="monthly", detail=detail))
        else:
            notes.append("Extra usage is enabled; no monthly cap reported.")
    if not windows and not notes:
        notes.append("No subscription usage or limit windows reported by Claude.")
    return {"plan": _text(plan, 40).title(), "windows": windows[:MAX_WINDOWS], "notes": notes,
            "reset_credits": parse_claude_reset_credits(data.get("cedar_ember"))}


_claude_cache: dict[str, dict[str, Any]] = {}
_claude_blocked: dict[str, float] = {}


def _claude_cli_version() -> str:
    executable = cli_path()
    return (cli_version(executable) if executable else None) or CLAUDE_CLI_VERSION


async def _claude_fetch(client: httpx.AsyncClient, token: str, plan: str, pid: str = "claude") -> dict[str, Any]:
    key = f"{pid}:{hashlib.sha256(token.encode()).hexdigest()}"
    def stale() -> dict[str, Any]:
        if key not in _claude_cache:
            raise UsageError("HTTP 429: Claude usage is rate limited; try again later")
        result = copy.deepcopy(_claude_cache[key])
        result["stale"] = True
        result["notes"].append("Claude usage is stale while the endpoint is rate limited.")
        return result
    if _claude_blocked.get(key, 0) > time.time():
        return stale()
    # Extra accounts never start the CLI, not even for its version.
    version = await asyncio.to_thread(_claude_cli_version) if pid == "claude" else CLAUDE_CLI_VERSION
    headers = {"authorization": f"Bearer {token}", "accept": "application/json", "content-type": "application/json",
               "anthropic-beta": "oauth-2025-04-20", "user-agent": f"claude-cli/{version} (external, cli)"}
    response = await client.get(CLAUDE_OAUTH_URL, headers=headers, follow_redirects=False)
    plain = response.status_code == 400 or (response.status_code == 403 and b"user:profile" not in response.content)
    if plain:
        headers["user-agent"] = "claude-code/2.1.0"
        response = await client.get(CLAUDE_URL, headers=headers, follow_redirects=False)
    if response.status_code == 429:
        now = time.time()
        raw = response.headers.get("retry-after", "")
        try:
            until = now + float(raw)
        except ValueError:
            try:
                until = parsedate_to_datetime(raw).timestamp()
            except (ValueError, TypeError, OverflowError):
                until = 0
        _claude_blocked[key] = until if math.isfinite(until) and until > now else now + 300
        return stale()
    if response.status_code != 200:
        raise UsageError(f"HTTP {response.status_code} from the usage endpoint")
    if len(response.content) > MAX_BODY:
        raise UsageError("the usage response was too large")
    try:
        data = response.json()
    except ValueError:
        raise UsageError("the usage response was not JSON") from None
    if not isinstance(data, Mapping):
        raise UsageError("the usage response had an unexpected shape")
    result = parse_claude_oauth(data, plan)
    if plain:
        result["reset_credits"] = None
    _claude_blocked.pop(key, None)
    _claude_cache[key] = copy.deepcopy(result)
    return result


async def _claude_direct(client: httpx.AsyncClient, pid: str = "claude") -> dict[str, Any]:
    auth = _auth(pid)
    if pid != "claude":
        # Never the CLI: its profile and /usage belong to the first account.
        headers = await auth.headers()
        return await _claude_fetch(client, headers["authorization"].removeprefix("Bearer "), "", pid)
    try:
        token = await asyncio.to_thread(auth._token) if hasattr(auth, "_token") else None
    except ExpiredCredentials:
        raise UsageError("Claude OAuth credentials expired; sign in again with Claude Code") from None
    if token:
        return await _claude_fetch(client, token, "")
    return await _claude(client)


async def _claude(client: httpx.AsyncClient) -> dict[str, Any]:
    executable = cli_path()
    if executable is None:
        raise UsageError("Claude Code is not installed")
    status = await asyncio.to_thread(claude_status)
    plan = status.get("subscriptionType") if isinstance(status, dict) else None
    try:
        credential = await asyncio.to_thread(oauth_credentials, child_env())
    except ExpiredCredentials:
        raise UsageError("Claude OAuth credentials expired; sign in again with Claude Code") from None
    if credential is not None:
        token, credential_plan = credential
        try:
            return await _claude_fetch(client, token, plan or credential_plan)
        except UsageError as exc:
            if not str(exc).startswith(("HTTP 401", "HTTP 403")):
                raise
    text = await interactive_usage(executable, child_env(), CLAUDE_USAGE_TIMEOUT)
    if text is None:
        raise UsageError("Claude CLI usage unavailable; open `claude` and run /usage to check sign-in or setup")
    result = parse_claude(text)
    result["plan"] = _text(plan, 40).title()
    return result


def parse_agy(data: Mapping[str, Any]) -> dict[str, Any]:
    """`agy --print /usage --output-format json`: `command.data.groups[].buckets[]` with `remaining_fraction`."""
    result = data.get("command") if isinstance(data.get("command"), Mapping) else {}
    groups = (result.get("data") or {}).get("groups") if isinstance(result.get("data"), Mapping) else None
    windows: list[dict[str, Any]] = []
    for group in groups if isinstance(groups, list) else ():
        for bucket in group.get("buckets", ()) if isinstance(group, Mapping) else ():
            if not isinstance(bucket, Mapping):
                continue
            remaining = _number(bucket.get("remaining_fraction"))
            used = None if remaining is None else round(min(max(1 - remaining, 0.0), 1.0) * 100, 1)
            period = {"5h": FIVE_HOURS, "weekly": WEEK}.get(str(bucket.get("window")))
            reset = bucket.get("reset_time")
            try:
                resets_at = int(datetime.fromisoformat(reset).timestamp()) if isinstance(reset, str) else None
            except ValueError:
                resets_at = None
            windows.append(_window(f"{group.get('name', 'Models')} · {str(bucket.get('name', 'Limit')).replace(' Remaining', '')}",
                                   used, resets_at, period=period, detail=bucket.get("description") or ""))
    if not windows:
        raise UsageError("Antigravity /usage returned no limit windows")
    return {"plan": "", "windows": windows[:MAX_WINDOWS], "notes": []}


AGY_USAGE_TIMEOUT = 20.0


async def _agy(_client: httpx.AsyncClient, _account: str = "agy") -> dict[str, Any]:
    """Antigravity external-worker usage from the CLI's own `/usage` command; no model turn, no credential read."""
    from .workers.base import child_env as worker_env
    from .workers.registry import cli_path as zmx_cli

    executable = zmx_cli("agy")
    if not executable:
        raise UsageError("Antigravity CLI is not installed")
    process = await asyncio.create_subprocess_exec(
        executable, "--print", "/usage", "--output-format", "json", env=worker_env(), cwd="/tmp",
        stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL, start_new_session=True)
    try:
        raw = await asyncio.wait_for(process.stdout.read(MAX_BODY), AGY_USAGE_TIMEOUT)
    except TimeoutError:
        raise UsageError("Antigravity /usage timed out; run `agy` and check sign-in") from None
    finally:
        if process.returncode is None:
            process.kill()
        await process.wait()
    try:
        data = json.loads(raw)
    except ValueError:
        raise UsageError("Antigravity /usage was not readable; run `agy` and check sign-in") from None
    return parse_agy(data if isinstance(data, Mapping) else {})


_LIMIT_SOURCES = {
    "agy": _agy,
    "codex": _codex,
    "claude": _claude_direct,
    "grok": _grok,
    "copilot": _copilot,
    "opencode": _opencode,
    "opendesign": _opendesign,
}


def _auth(account: str) -> Any:
    return SIGN_INS[account]() if account in SIGN_INS else sign_in_for(account)


def _signed_in(account: str) -> bool:
    try:
        return _auth(account).logged_in()
    except Exception:  # noqa: BLE001 - an unreadable credential store means "not connected" here
        return False


def _extra_accounts(base: str) -> list[str]:
    try:
        return [a.id for a in accounts.list_accounts(base) if a.state == "active"]
    except accounts.AccountsError:  # first accounts need no registry; doctor reports the broken file
        return []


def connected_providers() -> list[str]:
    """Every signed-in account, in the provider table's order, extra accounts after their provider."""
    out: list[str] = []
    for pid in LABELS:
        if pid not in SIGN_INS or pid == "agy":
            continue
        out += [account for account in (pid, *_extra_accounts(pid)) if _signed_in(account)]
    from .workers.registry import cli_path as zmx_cli
    from .workers.registry import enabled as zmx_enabled

    if zmx_enabled("agy") and zmx_cli("agy"):  # off (the default) asks for nothing and probes nothing
        out.append("agy")
    return out


async def _row(provider: str, client: httpx.AsyncClient) -> dict[str, Any]:
    base = provider if provider in LABELS else accounts.base_of(provider)
    row: dict[str, Any] = {"id": provider, "base": base,
                           "label": LABELS[base] if base == provider else accounts.label_of(provider),
                           "source": SOURCES.get(base, ""), "plan": "", "windows": [], "notes": [], "error": None,
                           "dashboard_url": DASHBOARD_URLS.get(base, ""), "reset_credits": None}
    fetcher = _LIMIT_SOURCES.get(base)
    if fetcher is None:
        row["notes"] = [NO_LIMITS_NOTE]
        return row
    try:
        async with asyncio.timeout(ROW_TIMEOUT):
            row |= await fetcher(client, provider)
    except UsageError as exc:
        row["error"] = str(exc)
    except AuthError as exc:
        row["error"] = _text(exc, 120)
    except TimeoutError:
        row["error"] = "timed out"
    except (httpx.HTTPError, OSError):
        row["error"] = "could not reach the provider"
    except Exception:  # noqa: BLE001 - a row never leaks a traceback or a credential
        row["error"] = "could not read usage"
    return row


async def providers_usage(client: httpx.AsyncClient | None = None) -> dict[str, Any]:
    """One row per connected provider; limit windows where the provider reports them."""
    wanted = await asyncio.to_thread(connected_providers)
    own = client is None
    # Building the client loads the CA bundle into a new SSL context: ~150 ms of CPU on a slow machine, off the loop.
    client = client or await asyncio.to_thread(httpx.AsyncClient, timeout=15.0)
    try:
        rows = await asyncio.gather(*(_row(p, client) for p in wanted))
    finally:
        if own:
            await client.aclose()
    return {"fetched": datetime.now(UTC).timestamp(), "providers": list(rows)}


def _current_row(row: dict[str, Any]) -> dict[str, Any] | None:
    """A saved row as it applies now, from local files only; None when its account is gone.

    Runs on the event loop, so it must not start the CLI or a Keychain lookup."""
    account, base = row.get("id"), row.get("base")
    if base not in SIGN_INS:  # agy, or a row saved before rows named their base
        return row
    try:
        if account != base:
            record = accounts.get(account)
            if record is None or record.state != "active" or not _signed_in(account):
                return None
            return {**row, "label": record.label}
        if base == "claude":
            auth = _auth(account)
            # `logged_in()` asks the Keychain for a CLI profile; a disconnect removes the stored entry.
            store = getattr(auth, "store", None)
            return row if store is None or store.read(auth.entry) is not None else None
    except Exception:  # noqa: BLE001 - unreadable local state means "not connected" here
        return None
    return row if _signed_in(account) else None


class UsageCache:
    """One durable snapshot shared by clients and the daemon's periodic refresh."""

    def __init__(self, store: Any, interval: Callable[[], int]) -> None:
        self.store = store
        self.db = store.db
        self.interval = interval
        self.lock = asyncio.Lock()
        self.db.execute("create table if not exists provider_usage_cache (id integer primary key, snapshot text not null)")
        self.db.commit()
        row = self.db.execute("select snapshot from provider_usage_cache where id = 1").fetchone()
        self.value = json.loads(row[0]) if row else {"fetched": None, "providers": []}

    def snapshot(self) -> dict[str, Any]:
        """The saved numbers for the accounts that are still signed in, under their current names."""
        rows = [row for row in map(_current_row, self.value["providers"]) if row is not None]
        return {**self.value, "providers": rows}

    async def refresh(self) -> dict[str, Any]:
        previous = self.value
        async with self.lock:
            if self.value is not previous:
                return self.snapshot()
            value = await providers_usage()
            def save(target: Any) -> None:
                with target.db:
                    target.db.execute("insert or replace into provider_usage_cache (id, snapshot) values (1, ?)",
                                      (json.dumps(value),))
            await self.store.w.run(save)
            self.value = value
            return self.snapshot()

    async def run(self) -> None:
        while True:
            fetched = self.value.get("fetched") or 0
            if time.time() >= fetched + self.interval() * 60:
                try:
                    await self.refresh()
                except Exception:  # noqa: BLE001 - retain the last snapshot and retry later
                    await asyncio.sleep(60)
            await asyncio.sleep(2)
