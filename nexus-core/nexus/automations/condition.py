"""Deterministic automation conditions: a JSONPath subset to select matches and a small `where` expression to filter them.

Paths start at `$` (the tool result) or `@` (the current match) and continue with `.name`, `['name']`, `[n]` (negative
counts from the end), `[*]` and `.*` (every item of a list or every value of a mapping). A path that does not resolve
selects nothing; it is not an error.

`where` is evaluated once per match:

    @.priority in ['high', 'urgent'] and not (@.status == 'done' or @.labels contains 'wontfix')

Operators: `==`, `!=`, `<`, `<=`, `>`, `>=`, `in` (left is in a list, or a substring of a string), `contains` (the
reverse), `and`, `or`, `not`, parentheses. A bare path is true when it resolves to a truthy value. Literals: single- or
double-quoted strings, numbers, `true`, `false`, `null` and `[...]` lists of literals. Comparing values of different
types (a string with a number) is false, never an error.
"""
from __future__ import annotations

import json
import re
from dataclasses import dataclass
from typing import Any

MAX_MATCHES = 200
_MISSING = object()


class ConditionError(ValueError):
    pass


# -- paths -------------------------------------------------------------------------------------------------------------

_SEGMENT = re.compile(r"""\.(\*|[A-Za-z_][\w-]*)|\[\s*(\*|-?\d+|'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*")\s*\]""")


@dataclass(frozen=True, slots=True)
class Path:
    root: str  # "$" or "@"
    steps: tuple[Any, ...]  # str keys, int indexes, or "*" (wildcard, stored as None)
    text: str

    @classmethod
    def parse(cls, text: str) -> Path:
        text = text.strip()
        if not text or text[0] not in "$@":
            raise ConditionError(f"path {text!r} must start with $ or @")
        steps: list[Any] = []
        at = 1
        while at < len(text):
            match = _SEGMENT.match(text, at)
            if not match:
                raise ConditionError(f"bad path {text!r} at {text[at:]!r}")
            name, bracket = match.group(1), match.group(2)
            if name is not None:
                steps.append(None if name == "*" else name)
            elif bracket == "*":
                steps.append(None)
            elif bracket[0] in "'\"":
                steps.append(_unquote(bracket))
            else:
                steps.append(int(bracket))
            at = match.end()
        return cls(text[0], tuple(steps), text)

    def select(self, root: Any, current: Any = None) -> list[Any]:
        values = [root if self.root == "$" else current]
        for step in self.steps:
            out: list[Any] = []
            for value in values:
                if step is None:
                    if isinstance(value, list):
                        out.extend(value)
                    elif isinstance(value, dict):
                        out.extend(value.values())
                elif isinstance(step, int):
                    if isinstance(value, list) and -len(value) <= step < len(value):
                        out.append(value[step])
                elif isinstance(value, dict) and step in value:
                    out.append(value[step])
            values = out
        return values

    def first(self, root: Any, current: Any = None) -> Any:
        found = self.select(root, current)
        return found[0] if found else _MISSING


def _unquote(text: str) -> str:
    quote = text[0]
    body = text[1:-1]
    return re.sub(r"\\(.)", r"\1", body) if quote == "'" else json.loads(text)


# -- expressions -------------------------------------------------------------------------------------------------------

_TOKEN = re.compile(r"""
    \s*(?:
      (?P<op>==|!=|<=|>=|<|>|\(|\)|\[|\]|,)
    | (?P<string>'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*")
    | (?P<number>-?\d+(?:\.\d+)?)
    | (?P<path>[$@](?:\.(?:\*|[A-Za-z_][\w-]*)|\[\s*(?:\*|-?\d+|'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*")\s*\])*)
    | (?P<word>[A-Za-z_]+)
    )""", re.VERBOSE)
_COMPARE = ("==", "!=", "<", "<=", ">", ">=", "in", "contains")


def _tokens(text: str) -> list[tuple[str, Any]]:
    out: list[tuple[str, Any]] = []
    at = 0
    while at < len(text):
        if text[at:].strip() == "":
            break
        match = _TOKEN.match(text, at)
        if not match or match.end() == at:
            raise ConditionError(f"cannot read the expression at {text[at:].strip()[:30]!r}")
        at = match.end()
        if match.group("op"):
            out.append(("op", match.group("op")))
        elif match.group("string"):
            out.append(("lit", _unquote(match.group("string"))))
        elif match.group("number"):
            number = match.group("number")
            out.append(("lit", float(number) if "." in number else int(number)))
        elif match.group("path"):
            out.append(("path", Path.parse(match.group("path"))))
        else:
            word = match.group("word")
            lowered = word.lower()
            if lowered in ("and", "or", "not", "in", "contains"):
                out.append(("op", lowered))
            elif lowered in ("true", "false", "null"):
                out.append(("lit", {"true": True, "false": False, "null": None}[lowered]))
            else:
                raise ConditionError(f"unknown word {word!r}; quote strings and start paths with @ or $")
    return out


class _Parser:
    def __init__(self, text: str) -> None:
        self.text = text
        self.items = _tokens(text)
        self.at = 0

    def peek(self) -> tuple[str, Any] | None:
        return self.items[self.at] if self.at < len(self.items) else None

    def take(self, value: str | None = None) -> tuple[str, Any]:
        item = self.peek()
        if item is None or (value is not None and item != ("op", value)):
            raise ConditionError(f"expected {value or 'more'} in {self.text!r}")
        self.at += 1
        return item

    def parse(self) -> Any:
        node = self.disjunction()
        if self.peek() is not None:
            raise ConditionError(f"unexpected {self.peek()[1]!r} in {self.text!r}")  # type: ignore[index]
        return node

    def disjunction(self) -> Any:
        node = self.conjunction()
        while self.peek() == ("op", "or"):
            self.take()
            node = ("or", node, self.conjunction())
        return node

    def conjunction(self) -> Any:
        node = self.negation()
        while self.peek() == ("op", "and"):
            self.take()
            node = ("and", node, self.negation())
        return node

    def negation(self) -> Any:
        if self.peek() == ("op", "not"):
            self.take()
            return ("not", self.negation())
        return self.comparison()

    def comparison(self) -> Any:
        left = self.operand()
        item = self.peek()
        if item is not None and item[0] == "op" and item[1] in _COMPARE:
            self.take()
            return ("cmp", item[1], left, self.operand())
        return ("truthy", left)

    def operand(self) -> Any:
        item = self.take()
        if item == ("op", "("):
            node = self.disjunction()
            self.take(")")
            return ("group", node)
        if item == ("op", "["):
            values: list[Any] = []
            while self.peek() != ("op", "]"):
                value = self.take()
                if value[0] != "lit":
                    raise ConditionError("a list holds only literal values")
                values.append(value[1])
                if self.peek() == ("op", ","):
                    self.take()
            self.take("]")
            return ("lit", values)
        if item[0] in ("lit", "path"):
            return item
        raise ConditionError(f"unexpected {item[1]!r} in {self.text!r}")


def _value(node: Any, root: Any, current: Any) -> Any:
    kind = node[0]
    if kind == "lit":
        return node[1]
    if kind == "path":
        return node[1].first(root, current)
    return _truth(node[1], root, current)


def _same_kind(a: Any, b: Any) -> bool:
    number = (int, float)
    if isinstance(a, bool) or isinstance(b, bool):
        return isinstance(a, bool) and isinstance(b, bool)
    return (isinstance(a, number) and isinstance(b, number)) or type(a) is type(b)


def _compare(op: str, a: Any, b: Any) -> bool:
    if a is _MISSING or b is _MISSING:
        return op == "!=" and not (a is _MISSING and b is _MISSING)
    if op in ("in", "contains"):
        needle, hay = (a, b) if op == "in" else (b, a)
        if isinstance(hay, str):
            return isinstance(needle, str) and needle in hay
        if isinstance(hay, list):
            return needle in hay
        if isinstance(hay, dict):
            return isinstance(needle, str) and needle in hay
        return False
    if op == "==":
        return _same_kind(a, b) and a == b
    if op == "!=":
        return not (_same_kind(a, b) and a == b)
    if not _same_kind(a, b) or not isinstance(a, (int, float, str)) or isinstance(a, bool):
        return False
    return {"<": a < b, "<=": a <= b, ">": a > b, ">=": a >= b}[op]


def _truth(node: Any, root: Any, current: Any) -> bool:
    kind = node[0]
    if kind == "or":
        return _truth(node[1], root, current) or _truth(node[2], root, current)
    if kind == "and":
        return _truth(node[1], root, current) and _truth(node[2], root, current)
    if kind == "not":
        return not _truth(node[1], root, current)
    if kind == "group":
        return _truth(node[1], root, current)
    if kind == "cmp":
        return _compare(node[1], _value(node[2], root, current), _value(node[3], root, current))
    value = _value(node[1], root, current)
    return value is not _MISSING and bool(value)


@dataclass(frozen=True, slots=True)
class Expression:
    text: str
    tree: Any

    @classmethod
    def parse(cls, text: object) -> Expression:
        if not isinstance(text, str) or not text.strip():
            raise ConditionError("where must be a non-empty expression")
        return cls(text, _Parser(text).parse())

    def test(self, root: Any, current: Any) -> bool:
        return _truth(self.tree, root, current)


# -- the deterministic condition -----------------------------------------------------------------------------------------

@dataclass(frozen=True, slots=True)
class Selector:
    match: Path
    where: Expression | None = None
    key: Path | None = None

    @classmethod
    def parse(cls, match: object, where: object = None, key: object = None) -> Selector:
        if not isinstance(match, str):
            raise ConditionError("match must be a path such as $.issues[*]")
        parsed_key = None
        if key is not None:
            if not isinstance(key, str):
                raise ConditionError("key must be a path such as @.id")
            parsed_key = Path.parse(key)
        return cls(Path.parse(match), Expression.parse(where) if where is not None else None, parsed_key)

    def run(self, result: Any) -> list[dict[str, Any]]:
        """`[{key, value}]` for every selected match that passes `where`, at most MAX_MATCHES."""
        out: list[dict[str, Any]] = []
        for item in self.match.select(result):
            if self.where is not None and not self.where.test(result, item):
                continue
            out.append({"key": match_key(item, self.key, result), "value": item})
            if len(out) >= MAX_MATCHES:
                break
        return out


def match_key(item: Any, key: Path | None, root: Any) -> str:
    if key is not None:
        found = key.first(root, item)
        if found is not _MISSING:
            item = found
    if isinstance(item, str):
        return item
    return json.dumps(item, sort_keys=True, separators=(",", ":"), default=str)
