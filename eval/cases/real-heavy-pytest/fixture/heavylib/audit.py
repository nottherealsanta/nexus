"""Audit trail helpers and deterministic summaries."""

from dataclasses import dataclass, field
from .config import DEFAULT_SETTINGS


@dataclass(frozen=True)
class AuditEvent:
    kind: str
    subject: str
    detail: str = ""
    sequence: int = 0


@dataclass
class AuditLog:
    limit: int = DEFAULT_SETTINGS.audit_limit
    events: list = field(default_factory=list)
    next_sequence: int = 1

    def record(self, kind, subject, detail=""):
        event = AuditEvent(kind=kind, subject=subject, detail=detail, sequence=self.next_sequence)
        self.next_sequence += 1
        self.events.append(event)
        if len(self.events) > self.limit:
            self.events = self.events[-self.limit:]
        return event

    def filter(self, kind=None, subject=None):
        out = []
        for event in self.events:
            if kind is not None and event.kind != kind:
                continue
            if subject is not None and event.subject != subject:
                continue
            out.append(event)
        return out

    def count_by_kind(self):
        counts = {}
        for event in self.events:
            counts[event.kind] = counts.get(event.kind, 0) + 1
        return dict(sorted(counts.items()))

    def latest(self, subject=None):
        for event in reversed(self.events):
            if subject is None or event.subject == subject:
                return event
        return None

    def render(self):
        return [
            f"{event.sequence:04d} {event.kind} {event.subject} {event.detail}".rstrip()
            for event in self.events
        ]


def event_index(log):
    return {event.sequence: event for event in log.events}


def events_for_kind(log, kind):
    return [event for event in log.events if event.kind == kind]


def summarize_events(log):
    counts = log.count_by_kind()
    return "; ".join(f"{kind}={count}" for kind, count in sorted(counts.items()))


def diff_event_lists(left, right):
    left_ids = {event.sequence for event in left.events}
    right_ids = {event.sequence for event in right.events}
    only_left = [event for event in left.events if event.sequence not in right_ids]
    only_right = [event for event in right.events if event.sequence not in left_ids]
    return only_left, only_right


def replay_kinds(log):
    return [event.kind for event in log.events]


def last_n(log, count):
    if count <= 0:
        return []
    return log.events[-count:]


def has_event(log, kind, subject=None):
    return log.latest(subject) is not None and any(
        event.kind == kind and (subject is None or event.subject == subject)
        for event in log.events
    )
