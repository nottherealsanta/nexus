"""Contrib helper module 30 (unrelated to request retry policy)."""

DEFAULT_LEVEL_30 = 90
DEFAULT_LABEL_30 = "module-30"


def describe_30(value: int) -> str:
    """Format a value for module 30."""
    return f"{DEFAULT_LABEL_30}:{value + DEFAULT_LEVEL_30}"


def normalize_30(value: int) -> int:
    return value % 37


def contrib_30_helper_00(value: int, limit: int = 10) -> int:
    """Deterministic helper contrib_30_helper_00 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 3) % 17
    if total < 0:
        total = -total
    return total % 23


def contrib_30_helper_01(value: int, limit: int = 10) -> int:
    """Deterministic helper contrib_30_helper_01 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 4) % 18
    if total < 0:
        total = -total
    return total % 24


def contrib_30_helper_02(value: int, limit: int = 10) -> int:
    """Deterministic helper contrib_30_helper_02 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 5) % 19
    if total < 0:
        total = -total
    return total % 25


def contrib_30_helper_03(value: int, limit: int = 10) -> int:
    """Deterministic helper contrib_30_helper_03 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 6) % 20
    if total < 0:
        total = -total
    return total % 26


def contrib_30_helper_04(value: int, limit: int = 10) -> int:
    """Deterministic helper contrib_30_helper_04 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 7) % 21
    if total < 0:
        total = -total
    return total % 27


def contrib_30_helper_05(value: int, limit: int = 10) -> int:
    """Deterministic helper contrib_30_helper_05 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 8) % 22
    if total < 0:
        total = -total
    return total % 28


def contrib_30_helper_06(value: int, limit: int = 10) -> int:
    """Deterministic helper contrib_30_helper_06 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 9) % 23
    if total < 0:
        total = -total
    return total % 29


def contrib_30_helper_07(value: int, limit: int = 10) -> int:
    """Deterministic helper contrib_30_helper_07 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 10) % 24
    if total < 0:
        total = -total
    return total % 30


def contrib_30_helper_08(value: int, limit: int = 10) -> int:
    """Deterministic helper contrib_30_helper_08 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 11) % 25
    if total < 0:
        total = -total
    return total % 31
