def retry_delay(attempt: int) -> int:
    """Delay before the next attempt, in seconds."""
    return min(2 ** attempt, 30)


def should_retry(attempt: int, max_attempts: int) -> bool:
    return attempt < max_attempts
