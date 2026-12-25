"""Print Python's Manager prompt, tool definitions and redaction answers for one fixed corpus."""
import json
import random
import sys

from nexus.manager.prompt import PROMPT
from nexus.manager.redact import redact
from nexus.manager.tools import definitions

rng = random.Random(26)
alphabet = list("abcXYZ019 _-=\"'.:/@\\\n\t") + ["sk-", "AKIA", "ghp_", "Bearer ", "api_key", "password", "eyJ", "±", "é"]
samples = [
    "", "plain text", "API_KEY = \"hunter22\" ok", "password:abc123def", "secret='abcd'",
    "-----BEGIN RSA PRIVATE KEY-----\nMIIE\n-----END RSA PRIVATE KEY-----",
    "-----BEGIN PRIVATE KEY-----\nMIIE unfinished",
    "sk-abcdefghijklmnop1234", "ghp_abcdefghijklmnopqrstuvwxyz", "github_pat_abcdefghijklmnopqrstuv",
    "AKIAABCDEFGHIJKLMNOP", "xoxb-1234567890-abc", "eyJhbGciOiJI.eyJzdWIiOiIx.SflKxwRJSMeK",
    "Authorization: Bearer abcdefghijklmnopqrstu", "é sk-abcdefghijklmnop1234 ü", "token=123456",
    "the token is fine", "credential: 'aaaa\\'bbbb'", "my_api-key=qwertyui", "PASSWORD = short", "secret=\"\\n\"",
    "a secret=12345 b", "apiKey: \"0123456789\"", "two: sk-aaaaaaaaaaaaaaaa and sk-bbbbbbbbbbbbbbbb",
]
corpus = list(samples)
for _ in range(400):
    corpus.append("".join(rng.choice(alphabet) for _ in range(rng.randint(0, 60))))
print(json.dumps({
    "prompt": PROMPT,
    "definitions": definitions(),
    "corpus": corpus,
    "redacted": [redact(s) for s in corpus],
}))
