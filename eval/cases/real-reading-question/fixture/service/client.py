import time
import urllib.request

from .config import load_config
from .retry import retry_delay, should_retry


def fetch(url, overrides=None):
    config = load_config(overrides)
    attempt = 0
    while True:
        try:
            with urllib.request.urlopen(url, timeout=config["timeout"]) as response:
                return response.read()
        except OSError:
            if not should_retry(attempt, config["max_attempts"]):
                raise
            time.sleep(retry_delay(attempt))
            attempt += 1
