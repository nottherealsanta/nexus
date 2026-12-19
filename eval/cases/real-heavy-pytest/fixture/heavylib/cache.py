"""Small bounded cache used by inventory and pricing lookups."""

from collections import OrderedDict
from .config import DEFAULT_SETTINGS


class MemoryCache:
    def __init__(self, limit=DEFAULT_SETTINGS.cache_limit):
        if limit <= 0:
            raise ValueError("limit must be positive")
        self.limit = limit
        self._data = OrderedDict()
        self.hits = 0
        self.misses = 0

    def get(self, key, default=None):
        if key in self._data:
            self.hits += 1
            self._data.move_to_end(key)
            return self._data[key]
        self.misses += 1
        return default

    def put(self, key, value):
        self._data[key] = value
        self._data.move_to_end(key)
        while len(self._data) > self.limit:
            self._data.popitem(last=False)
        return value

    def remove(self, key):
        return self._data.pop(key, None)

    def clear(self):
        self._data.clear()

    def __len__(self):
        return len(self._data)

    def __contains__(self, key):
        return key in self._data

    def stats(self):
        total = self.hits + self.misses
        return {
            "size": len(self._data),
            "hits": self.hits,
            "misses": self.misses,
            "hit_rate": (self.hits / total) if total else 0.0,
        }


class CachedPricing:
    def __init__(self, cache=None):
        self.cache = cache or MemoryCache()

    def discount(self, cents, bps, compute):
        key = ("discount", cents, bps)
        if key in self.cache:
            return self.cache.get(key)
        value = compute(cents, bps)
        return self.cache.put(key, value)


class TwoLevelCache:
    def __init__(self, hot_limit=8, cold_limit=64):
        self.hot = MemoryCache(hot_limit)
        self.cold = MemoryCache(cold_limit)

    def get(self, key, default=None):
        found = self.hot.get(key, None)
        if found is not None:
            return found
        found = self.cold.get(key, None)
        if found is not None:
            self.hot.put(key, found)
            return found
        return default

    def put(self, key, value):
        self.hot.put(key, value)
        self.cold.put(key, value)
        return value

    def stats(self):
        return {"hot": self.hot.stats(), "cold": self.cold.stats()}


def memoize_key(*parts):
    return "|".join(repr(part) for part in parts)


def evict_prefix(cache, prefix):
    removed = 0
    for key in list(cache._data):
        if str(key).startswith(prefix):
            cache.remove(key)
            removed += 1
    return removed


def cache_size_bytes_estimate(cache):
    total = 0
    for key, value in cache._data.items():
        total += len(str(key)) + len(str(value))
    return total
