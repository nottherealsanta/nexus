def total(cents: int, quantity: int) -> int:
    return cents * quantity


def discounted(cents: int, percent: int) -> int:
    return cents - (cents * percent) // 100
