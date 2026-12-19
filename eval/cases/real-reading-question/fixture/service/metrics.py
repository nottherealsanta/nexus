COUNTERS = {}


def increment(name: str, amount: int = 1) -> None:
    COUNTERS[name] = COUNTERS.get(name, 0) + amount
