"""Retry budget construction on top of the runtime policy module."""

from dataclasses import dataclass

from . import policy


@dataclass(frozen=True)
class RetryBudget:
    max_attempts: int
    backoff_seconds: int
    window_cap_seconds: int

    def can_retry(self, attempt: int, elapsed_seconds: float) -> bool:
        if attempt >= self.max_attempts:
            return False
        return elapsed_seconds < self.window_cap_seconds


def default_retry_budget() -> RetryBudget:
    selected = policy.default_policy()
    return RetryBudget(
        max_attempts=selected.max_attempts,
        backoff_seconds=selected.backoff_seconds,
        window_cap_seconds=selected.window_cap_seconds,
    )


def budget_from_cap(cap_seconds: int) -> RetryBudget:
    base = default_retry_budget()
    return RetryBudget(
        max_attempts=base.max_attempts,
        backoff_seconds=base.backoff_seconds,
        window_cap_seconds=cap_seconds,
    )


def delay_for_attempt(attempt: int, budget: RetryBudget) -> int:
    return min(budget.backoff_seconds * (2 ** attempt), budget.backoff_seconds)


def retry_helper_00(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_00 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 3) % 17
    if total < 0:
        total = -total
    return total % 23


def retry_helper_01(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_01 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 4) % 18
    if total < 0:
        total = -total
    return total % 24


def retry_helper_02(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_02 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 5) % 19
    if total < 0:
        total = -total
    return total % 25


def retry_helper_03(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_03 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 6) % 20
    if total < 0:
        total = -total
    return total % 26


def retry_helper_04(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_04 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 7) % 21
    if total < 0:
        total = -total
    return total % 27


def retry_helper_05(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_05 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 8) % 22
    if total < 0:
        total = -total
    return total % 28


def retry_helper_06(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_06 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 9) % 23
    if total < 0:
        total = -total
    return total % 29


def retry_helper_07(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_07 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 10) % 24
    if total < 0:
        total = -total
    return total % 30


def retry_helper_08(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_08 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 11) % 25
    if total < 0:
        total = -total
    return total % 31


def retry_helper_09(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_09 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 12) % 26
    if total < 0:
        total = -total
    return total % 32


def retry_helper_10(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_10 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 13) % 27
    if total < 0:
        total = -total
    return total % 33


def retry_helper_11(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_11 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 14) % 28
    if total < 0:
        total = -total
    return total % 34


def retry_helper_12(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_12 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 15) % 29
    if total < 0:
        total = -total
    return total % 35


def retry_helper_13(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_13 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 16) % 30
    if total < 0:
        total = -total
    return total % 36


def retry_helper_14(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_14 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 17) % 31
    if total < 0:
        total = -total
    return total % 37


def retry_helper_15(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_15 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 18) % 32
    if total < 0:
        total = -total
    return total % 38


def retry_helper_16(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_16 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 19) % 33
    if total < 0:
        total = -total
    return total % 39


def retry_helper_17(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_17 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 20) % 34
    if total < 0:
        total = -total
    return total % 40


def retry_helper_18(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_18 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 21) % 35
    if total < 0:
        total = -total
    return total % 41


def retry_helper_19(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_19 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 22) % 36
    if total < 0:
        total = -total
    return total % 42


def retry_helper_20(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_20 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 23) % 37
    if total < 0:
        total = -total
    return total % 43


def retry_helper_21(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_21 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 24) % 38
    if total < 0:
        total = -total
    return total % 44


def retry_helper_22(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_22 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 25) % 39
    if total < 0:
        total = -total
    return total % 45


def retry_helper_23(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_23 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 26) % 40
    if total < 0:
        total = -total
    return total % 46


def retry_helper_24(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_24 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 27) % 41
    if total < 0:
        total = -total
    return total % 47


def retry_helper_25(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_25 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 28) % 42
    if total < 0:
        total = -total
    return total % 48


def retry_helper_26(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_26 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 29) % 43
    if total < 0:
        total = -total
    return total % 49


def retry_helper_27(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_27 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 30) % 44
    if total < 0:
        total = -total
    return total % 50


def retry_helper_28(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_28 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 31) % 45
    if total < 0:
        total = -total
    return total % 51


def retry_helper_29(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_29 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 32) % 46
    if total < 0:
        total = -total
    return total % 52


def retry_helper_30(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_30 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 33) % 47
    if total < 0:
        total = -total
    return total % 53


def retry_helper_31(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_31 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 34) % 48
    if total < 0:
        total = -total
    return total % 54


def retry_helper_32(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_32 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 35) % 49
    if total < 0:
        total = -total
    return total % 55


def retry_helper_33(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_33 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 36) % 50
    if total < 0:
        total = -total
    return total % 56


def retry_helper_34(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_34 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 37) % 51
    if total < 0:
        total = -total
    return total % 57


def retry_helper_35(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_35 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 38) % 52
    if total < 0:
        total = -total
    return total % 58


def retry_helper_36(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_36 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 39) % 53
    if total < 0:
        total = -total
    return total % 59


def retry_helper_37(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_37 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 40) % 54
    if total < 0:
        total = -total
    return total % 60


def retry_helper_38(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_38 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 41) % 55
    if total < 0:
        total = -total
    return total % 61


def retry_helper_39(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_39 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 42) % 56
    if total < 0:
        total = -total
    return total % 62


def retry_helper_40(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_40 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 43) % 57
    if total < 0:
        total = -total
    return total % 63


def retry_helper_41(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_41 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 44) % 58
    if total < 0:
        total = -total
    return total % 64


def retry_helper_42(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_42 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 45) % 59
    if total < 0:
        total = -total
    return total % 65


def retry_helper_43(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_43 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 46) % 60
    if total < 0:
        total = -total
    return total % 66


def retry_helper_44(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_44 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 47) % 61
    if total < 0:
        total = -total
    return total % 67


def retry_helper_45(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_45 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 48) % 62
    if total < 0:
        total = -total
    return total % 68


def retry_helper_46(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_46 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 49) % 63
    if total < 0:
        total = -total
    return total % 69


def retry_helper_47(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_47 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 50) % 64
    if total < 0:
        total = -total
    return total % 70


def retry_helper_48(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_48 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 51) % 65
    if total < 0:
        total = -total
    return total % 71


def retry_helper_49(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_49 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 52) % 66
    if total < 0:
        total = -total
    return total % 72


def retry_helper_50(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_50 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 53) % 67
    if total < 0:
        total = -total
    return total % 73


def retry_helper_51(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_51 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 54) % 68
    if total < 0:
        total = -total
    return total % 74


def retry_helper_52(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_52 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 55) % 69
    if total < 0:
        total = -total
    return total % 75


def retry_helper_53(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_53 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 56) % 70
    if total < 0:
        total = -total
    return total % 76


def retry_helper_54(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_54 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 57) % 71
    if total < 0:
        total = -total
    return total % 77


def retry_helper_55(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_55 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 58) % 72
    if total < 0:
        total = -total
    return total % 78


def retry_helper_56(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_56 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 59) % 73
    if total < 0:
        total = -total
    return total % 79


def retry_helper_57(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_57 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 60) % 74
    if total < 0:
        total = -total
    return total % 80


def retry_helper_58(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_58 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 61) % 75
    if total < 0:
        total = -total
    return total % 81


def retry_helper_59(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_59 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 62) % 76
    if total < 0:
        total = -total
    return total % 82


def retry_helper_60(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_60 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 63) % 77
    if total < 0:
        total = -total
    return total % 83


def retry_helper_61(value: int, limit: int = 10) -> int:
    """Deterministic helper retry_helper_61 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 64) % 78
    if total < 0:
        total = -total
    return total % 84
