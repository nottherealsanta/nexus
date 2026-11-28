"""When an automation is due: `every: 30m` intervals or 5-field cron, in local time, at minute resolution for cron.

Durations are `<n><unit>` with unit `s`, `m`, `h` or `d` (`90s`, `30m`, `6h`, `1d`); intervals shorter than a minute are
refused. Cron fields are minute, hour, day of month, month and day of week (0 or 7 is Sunday) and accept `*`, numbers,
lists (`1,15`), ranges (`1-5`) and steps (`*/15`, `0-30/10`). As in cron, when both day fields are restricted a day
matches either one.
"""
from __future__ import annotations

import re
from dataclasses import dataclass
from datetime import datetime, timedelta

_DURATION = re.compile(r"\s*(\d+)\s*([smhd])\s*\Z")
_UNITS = {"s": 1, "m": 60, "h": 3600, "d": 86400}
MIN_INTERVAL_SECONDS = 60
MAX_CRON_SEARCH_MINUTES = 366 * 24 * 60 * 5  # five years: covers Feb 29 and other rare days

_FIELDS = (("minute", 0, 59), ("hour", 0, 23), ("day of month", 1, 31), ("month", 1, 12), ("day of week", 0, 7))


def parse_duration(text: object) -> int:
    """Seconds in a duration such as `30m`; raises ValueError."""
    if not isinstance(text, str):
        raise ValueError("a duration is a string such as 30m, 6h or 1d")  # noqa: TRY004 - a content error, reported like the others
    match = _DURATION.match(text)
    if not match or int(match.group(1)) <= 0:
        raise ValueError(f"bad duration {text!r}; use a number and s, m, h or d, such as 30m")
    return int(match.group(1)) * _UNITS[match.group(2)]


def _field(text: str, name: str, low: int, high: int) -> frozenset[int]:
    values: set[int] = set()
    for part in text.split(","):
        body, _, step_text = part.partition("/")
        try:
            step = int(step_text) if step_text else 1
        except ValueError:
            raise ValueError(f"cron {name}: bad step {step_text!r}") from None
        if step <= 0:
            raise ValueError(f"cron {name}: step must be positive")
        if body == "*":
            start, end = low, high
        elif "-" in body:
            a, _, b = body.partition("-")
            try:
                start, end = int(a), int(b)
            except ValueError:
                raise ValueError(f"cron {name}: bad range {body!r}") from None
        else:
            try:
                start = int(body)
            except ValueError:
                raise ValueError(f"cron {name}: bad value {body!r}") from None
            end = high if step_text else start
        if not (low <= start <= high and low <= end <= high) or start > end:
            raise ValueError(f"cron {name}: {part!r} is outside {low}-{high}")
        values.update(range(start, end + 1, step))
    return frozenset(values)


@dataclass(frozen=True, slots=True)
class Cron:
    text: str
    minutes: frozenset[int]
    hours: frozenset[int]
    days: frozenset[int]
    months: frozenset[int]
    weekdays: frozenset[int]  # 0 = Sunday
    any_day: bool
    any_weekday: bool

    @classmethod
    def parse(cls, text: object) -> Cron:
        if not isinstance(text, str):
            raise ValueError("cron must be a string such as \"*/30 * * * *\"")  # noqa: TRY004 - a content error, reported like the others
        parts = text.split()
        if len(parts) != 5:
            raise ValueError("cron needs five fields: minute hour day-of-month month day-of-week")
        fields = [_field(part, name, low, high) for part, (name, low, high) in zip(parts, _FIELDS, strict=True)]
        weekdays = frozenset(0 if day == 7 else day for day in fields[4])
        return cls(text, fields[0], fields[1], fields[2], fields[3], weekdays,
                   any_day=parts[2] == "*", any_weekday=parts[4] == "*")

    def _day_ok(self, moment: datetime) -> bool:
        day = moment.day in self.days
        weekday = (moment.isoweekday() % 7) in self.weekdays
        if self.any_day and self.any_weekday:
            return True
        if self.any_day:
            return weekday
        if self.any_weekday:
            return day
        return day or weekday

    def next_after(self, moment: datetime) -> datetime:
        """The first matching minute strictly after `moment` (local, naive or aware as given)."""
        candidate = moment.replace(second=0, microsecond=0) + timedelta(minutes=1)
        for _ in range(MAX_CRON_SEARCH_MINUTES):
            if candidate.month not in self.months or not self._day_ok(candidate):
                candidate = (candidate + timedelta(days=1)).replace(hour=0, minute=0)
                continue
            if candidate.hour not in self.hours:
                candidate = (candidate + timedelta(hours=1)).replace(minute=0)
                continue
            if candidate.minute in self.minutes:
                return candidate
            candidate += timedelta(minutes=1)
        raise ValueError(f"cron {self.text!r} never matches")


@dataclass(frozen=True, slots=True)
class Schedule:
    every: int | None = None  # seconds
    cron: Cron | None = None

    @classmethod
    def parse(cls, every: object, cron: object) -> Schedule:
        if (every is None) == (cron is None):
            raise ValueError("set exactly one of every (such as 30m) or cron")
        if every is not None:
            seconds = parse_duration(every)
            if seconds < MIN_INTERVAL_SECONDS:
                raise ValueError("every must be at least 1m")
            return cls(every=seconds)
        parsed = Cron.parse(cron)
        parsed.next_after(datetime.now())  # refuses a cron that never matches
        return cls(cron=parsed)

    def describe(self) -> str:
        if self.cron is not None:
            return f"cron {self.cron.text}"
        seconds = self.every or 0
        for unit, size in (("d", 86400), ("h", 3600), ("m", 60)):
            if seconds % size == 0:
                return f"every {seconds // size}{unit}"
        return f"every {seconds}s"

    def next_after(self, now: float, anchor: float | None = None) -> float:
        """The next due time after `now`. An interval keeps its phase from `anchor` (the last scheduled time) when
        that is still ahead; a missed point is never replayed, so the result is always after `now`."""
        if self.cron is not None:
            return self.cron.next_after(datetime.fromtimestamp(now)).timestamp()
        interval = float(self.every or MIN_INTERVAL_SECONDS)
        if anchor is None:
            return now + interval
        due = anchor + interval
        if due > now:
            return due
        skipped = int((now - anchor) // interval)
        return anchor + (skipped + 1) * interval
