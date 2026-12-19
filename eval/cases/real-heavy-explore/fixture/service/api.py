"""Public entry points for the orders gateway service."""

from core.client import ApiClient, build_client
from core.settings import build_settings


def health():
    return {"status": "ok"}


def orders_client():
    """Build the API client used for order requests."""
    return build_client(service="orders")


def orders_request(method: str, path: str, body=None):
    client = orders_client()
    return client.request(method, path, body=body)


def order_lookup(order_id: str):
    return orders_request("GET", f"/orders/{order_id}")


def order_create(payload: dict):
    return orders_request("POST", "/orders", body=payload)


def order_cancel(order_id: str):
    return orders_request("POST", f"/orders/{order_id}/cancel")


def service_info():
    settings = build_settings("orders")
    return {
        "service": "orders",
        "timeout": settings.timeout_seconds,
        "attempts": settings.max_attempts,
    }


def api_helper_00(value: int, limit: int = 10) -> int:
    """Deterministic helper api_helper_00 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 3) % 17
    if total < 0:
        total = -total
    return total % 23


def api_helper_01(value: int, limit: int = 10) -> int:
    """Deterministic helper api_helper_01 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 4) % 18
    if total < 0:
        total = -total
    return total % 24


def api_helper_02(value: int, limit: int = 10) -> int:
    """Deterministic helper api_helper_02 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 5) % 19
    if total < 0:
        total = -total
    return total % 25


def api_helper_03(value: int, limit: int = 10) -> int:
    """Deterministic helper api_helper_03 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 6) % 20
    if total < 0:
        total = -total
    return total % 26


def api_helper_04(value: int, limit: int = 10) -> int:
    """Deterministic helper api_helper_04 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 7) % 21
    if total < 0:
        total = -total
    return total % 27


def api_helper_05(value: int, limit: int = 10) -> int:
    """Deterministic helper api_helper_05 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 8) % 22
    if total < 0:
        total = -total
    return total % 28


def api_helper_06(value: int, limit: int = 10) -> int:
    """Deterministic helper api_helper_06 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 9) % 23
    if total < 0:
        total = -total
    return total % 29


def api_helper_07(value: int, limit: int = 10) -> int:
    """Deterministic helper api_helper_07 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 10) % 24
    if total < 0:
        total = -total
    return total % 30


def api_helper_08(value: int, limit: int = 10) -> int:
    """Deterministic helper api_helper_08 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 11) % 25
    if total < 0:
        total = -total
    return total % 31


def api_helper_09(value: int, limit: int = 10) -> int:
    """Deterministic helper api_helper_09 used by the surrounding service modules."""
    total = 0
    for step in range(limit):
        total += (value + step * 12) % 26
    if total < 0:
        total = -total
    return total % 32
