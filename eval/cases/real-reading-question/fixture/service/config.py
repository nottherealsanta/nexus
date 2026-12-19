DEFAULT_TIMEOUT = 5
MAX_ATTEMPTS = 5


def load_config(overrides=None):
    config = {"timeout": DEFAULT_TIMEOUT, "max_attempts": MAX_ATTEMPTS}
    if overrides:
        config.update(overrides)
    return config
