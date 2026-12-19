from .client import fetch


def run_job(job):
    return fetch(job["url"], job.get("overrides"))
