from collections import deque


class JobQueue:
    def __init__(self):
        self._items = deque()

    def push(self, job):
        self._items.append(job)

    def pop(self):
        return self._items.popleft() if self._items else None
