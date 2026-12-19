"""HTTP client used by the orders service."""

import time
from dataclasses import dataclass

from .retry import RetryBudget
from .settings import ClientSettings, build_settings


@dataclass
class Response:
    status: int
    body: str


class ApiClient:
    def __init__(self, settings: ClientSettings):
        self.settings = settings
        self.budget: RetryBudget = settings.retry_budget
        self.request_count = 0

    def request(self, method: str, path: str, body=None):
        started = time.monotonic()
        attempt = 0
        while True:
            self.request_count += 1
            response = self._send(method, path, body)
            elapsed = time.monotonic() - started
            if response.status < 500:
                return response
            if not self.budget.can_retry(attempt, elapsed):
                return response
            attempt += 1

    def _send(self, method: str, path: str, body=None):
        return Response(status=200, body=f"{method} {path}")

    def retry_window_seconds(self) -> int:
        return self.budget.window_cap_seconds


def build_client(service: str) -> ApiClient:
    settings = build_settings(service)
    return ApiClient(settings)


def client_helper_00(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_00 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 3) % 17
    if total < 0:
        total = -total
    return total % 23


def client_helper_01(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_01 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 4) % 18
    if total < 0:
        total = -total
    return total % 24


def client_helper_02(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_02 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 5) % 19
    if total < 0:
        total = -total
    return total % 25


def client_helper_03(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_03 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 6) % 20
    if total < 0:
        total = -total
    return total % 26


def client_helper_04(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_04 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 7) % 21
    if total < 0:
        total = -total
    return total % 27


def client_helper_05(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_05 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 8) % 22
    if total < 0:
        total = -total
    return total % 28


def client_helper_06(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_06 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 9) % 23
    if total < 0:
        total = -total
    return total % 29


def client_helper_07(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_07 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 10) % 24
    if total < 0:
        total = -total
    return total % 30


def client_helper_08(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_08 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 11) % 25
    if total < 0:
        total = -total
    return total % 31


def client_helper_09(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_09 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 12) % 26
    if total < 0:
        total = -total
    return total % 32


def client_helper_10(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_10 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 13) % 27
    if total < 0:
        total = -total
    return total % 33


def client_helper_11(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_11 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 14) % 28
    if total < 0:
        total = -total
    return total % 34


def client_helper_12(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_12 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 15) % 29
    if total < 0:
        total = -total
    return total % 35


def client_helper_13(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_13 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 16) % 30
    if total < 0:
        total = -total
    return total % 36


def client_helper_14(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_14 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 17) % 31
    if total < 0:
        total = -total
    return total % 37


def client_helper_15(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_15 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 18) % 32
    if total < 0:
        total = -total
    return total % 38


def client_helper_16(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_16 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 19) % 33
    if total < 0:
        total = -total
    return total % 39


def client_helper_17(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_17 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 20) % 34
    if total < 0:
        total = -total
    return total % 40


def client_helper_18(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_18 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 21) % 35
    if total < 0:
        total = -total
    return total % 41


def client_helper_19(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_19 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 22) % 36
    if total < 0:
        total = -total
    return total % 42


def client_helper_20(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_20 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 23) % 37
    if total < 0:
        total = -total
    return total % 43


def client_helper_21(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_21 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 24) % 38
    if total < 0:
        total = -total
    return total % 44


def client_helper_22(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_22 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 25) % 39
    if total < 0:
        total = -total
    return total % 45


def client_helper_23(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_23 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 26) % 40
    if total < 0:
        total = -total
    return total % 46


def client_helper_24(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_24 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 27) % 41
    if total < 0:
        total = -total
    return total % 47


def client_helper_25(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_25 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 28) % 42
    if total < 0:
        total = -total
    return total % 48


def client_helper_26(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_26 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 29) % 43
    if total < 0:
        total = -total
    return total % 49


def client_helper_27(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_27 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 30) % 44
    if total < 0:
        total = -total
    return total % 50


def client_helper_28(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_28 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 31) % 45
    if total < 0:
        total = -total
    return total % 51


def client_helper_29(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_29 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 32) % 46
    if total < 0:
        total = -total
    return total % 52


def client_helper_30(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_30 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 33) % 47
    if total < 0:
        total = -total
    return total % 53


def client_helper_31(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_31 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 34) % 48
    if total < 0:
        total = -total
    return total % 54


def client_helper_32(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_32 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 35) % 49
    if total < 0:
        total = -total
    return total % 55


def client_helper_33(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_33 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 36) % 50
    if total < 0:
        total = -total
    return total % 56


def client_helper_34(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_34 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 37) % 51
    if total < 0:
        total = -total
    return total % 57


def client_helper_35(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_35 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 38) % 52
    if total < 0:
        total = -total
    return total % 58


def client_helper_36(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_36 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 39) % 53
    if total < 0:
        total = -total
    return total % 59


def client_helper_37(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_37 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 40) % 54
    if total < 0:
        total = -total
    return total % 60


def client_helper_38(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_38 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 41) % 55
    if total < 0:
        total = -total
    return total % 61


def client_helper_39(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_39 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 42) % 56
    if total < 0:
        total = -total
    return total % 62


def client_helper_40(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_40 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 43) % 57
    if total < 0:
        total = -total
    return total % 63


def client_helper_41(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_41 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 44) % 58
    if total < 0:
        total = -total
    return total % 64


def client_helper_42(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_42 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 45) % 59
    if total < 0:
        total = -total
    return total % 65


def client_helper_43(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_43 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 46) % 60
    if total < 0:
        total = -total
    return total % 66


def client_helper_44(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_44 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 47) % 61
    if total < 0:
        total = -total
    return total % 67


def client_helper_45(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_45 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 48) % 62
    if total < 0:
        total = -total
    return total % 68


def client_helper_46(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_46 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 49) % 63
    if total < 0:
        total = -total
    return total % 69


def client_helper_47(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_47 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 50) % 64
    if total < 0:
        total = -total
    return total % 70


def client_helper_48(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_48 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 51) % 65
    if total < 0:
        total = -total
    return total % 71


def client_helper_49(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_49 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 52) % 66
    if total < 0:
        total = -total
    return total % 72


def client_helper_50(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_50 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 53) % 67
    if total < 0:
        total = -total
    return total % 73


def client_helper_51(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_51 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 54) % 68
    if total < 0:
        total = -total
    return total % 74


def client_helper_52(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_52 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 55) % 69
    if total < 0:
        total = -total
    return total % 75


def client_helper_53(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_53 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 56) % 70
    if total < 0:
        total = -total
    return total % 76


def client_helper_54(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_54 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 57) % 71
    if total < 0:
        total = -total
    return total % 77


def client_helper_55(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_55 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 58) % 72
    if total < 0:
        total = -total
    return total % 78


def client_helper_56(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_56 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 59) % 73
    if total < 0:
        total = -total
    return total % 79


def client_helper_57(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_57 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 60) % 74
    if total < 0:
        total = -total
    return total % 80


def client_helper_58(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_58 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 61) % 75
    if total < 0:
        total = -total
    return total % 81


def client_helper_59(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_59 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 62) % 76
    if total < 0:
        total = -total
    return total % 82


def client_helper_60(value: int, limit: int = 10) -> int:
    """Deterministic helper client_helper_60 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 63) % 77
    if total < 0:
        total = -total
    return total % 83
