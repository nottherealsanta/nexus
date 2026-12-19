import pytest

from calc import average, clamp


@pytest.mark.parametrize(
    "values,expected",
    [
        ([1, 2, 3], 2.0),
        ([10, 20], 15.0),
        ([2, 2], 2.0),
        ([1], 1.0),
        ([0, 0], 0.0),
        ([5, 10, 15], 10.0),
        ([100, 200], 150.0),
        ([-4, 4], 0.0),
        ([-5, -15], -10.0),
        ([1, 2], 1.5),
        ([3, 4], 3.5),
        ([2, 3, 4], 3.0),
        ([7, 8, 9], 8.0),
        ([10, 12], 11.0),
        ([100, 101], 100.5),
        ([0, 5], 2.5),
        ([1, 4], 2.5),
        ([6, 9], 7.5),
        ([2, 8], 5.0),
        ([11, 13], 12.0),
    ],
)
def test_average(values, expected):
    assert average(values) == expected


@pytest.mark.parametrize(
    "value,low,high,expected",
    [
        (-1, 0, 10, 0),
        (0, 0, 10, 0),
        (5, 0, 10, 5),
        (10, 0, 10, 10),
        (11, 0, 10, 10),
        (3, 3, 3, 3),
        (-100, -50, -10, -50),
        (100, -50, -10, -10),
        (0, -1, 1, 0),
        (2, 2, 5, 2),
        (9, 2, 5, 5),
        (4, 1, 3, 3),
        (-2, 0, 1, 0),
        (7, 0, 7, 7),
        (8, 0, 7, 7),
        (50, 10, 20, 20),
        (15, 10, 20, 15),
        (-5, -5, 0, -5),
        (1, 1, 1, 1),
        (0, 0, 0, 0),
    ],
)
def test_clamp(value, low, high, expected):
    assert clamp(value, low, high) == expected


def test_average_rejects_empty():
    with pytest.raises(ValueError):
        average([])


def test_clamp_rejects_bad_bounds():
    with pytest.raises(ValueError):
        clamp(1, 5, 2)
