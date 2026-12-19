from .auth import bearer_header
from .models import Job
from .worker import run_job


def handle(request):
    token = request.get("token", "")
    job = Job(request["url"])
    return {"header": bearer_header(token), "body": run_job({"url": job.url})}
