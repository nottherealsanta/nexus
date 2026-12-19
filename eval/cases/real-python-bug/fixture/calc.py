"""Small arithmetic helpers."""


def average(values):
    if not values:
        raise ValueError("average needs at least one value")
    return sum(values) // len(values)


def clamp(value, low, high):
    if low > high:
        raise ValueError("low must not exceed high")
    return max(low, min(high, value))
