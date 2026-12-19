def bearer_header(token: str) -> dict:
    return {"Authorization": f"Bearer {token}"}


def is_authorized(headers: dict, token: str) -> bool:
    return headers.get("Authorization") == f"Bearer {token}"
