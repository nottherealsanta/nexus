from dataclasses import dataclass


@dataclass
class Job:
    url: str
    attempts: int = 0
