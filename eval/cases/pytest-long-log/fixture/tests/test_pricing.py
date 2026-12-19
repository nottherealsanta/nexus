import pytest
from shop.pricing import discounted, total


@pytest.mark.parametrize("n", range(300))
def test_batch(n):
    if n in (150, 275):
        actual = "a" * 3000
        expected = "b" * 3000
        assert actual == expected, f"case {n} mismatch: {actual} != {expected}"
    assert total(n, 2) == n * 2


def test_discount_basic():
    assert discounted(1000, 10) == 900
