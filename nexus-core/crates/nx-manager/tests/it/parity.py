"""Print Python's MCP tool definitions and difflib ratios for fixed samples."""
import difflib
import json
import random

from nexus.runtime import Runtime

listing = "server alpha:\n  alpha/read  Read a file\n\nserver beta:\n  beta/write  Write a file (x)"
samples = [
    ["", ""],
    ["abc", "abc"],
    ["auth refactor", "author refactor"],
    ["docs pass", "doxpass"],
    ["SQ light", "sqlite"],
    ["é", "é"],
    ["a" * 250, "a" * 250],
    ["a" * 150 + "b" * 100, "b" * 100 + "a" * 150],
]
rng = random.Random(26)
alphabet = "abcde xyz-_"
for _ in range(120):
    a = "".join(rng.choice(alphabet) for _ in range(rng.randint(0, 260)))
    b = "".join(rng.choice(alphabet) for _ in range(rng.randint(0, 260)))
    samples.append([a, b])
print(json.dumps({
    "mcp": [Runtime._mcp_definition(name, listing) for name in ("mcp_tool_search", "mcp_call")],
    "ratio_samples": samples,
    "ratios": [difflib.SequenceMatcher(None, a, b).ratio() for a, b in samples],
}))
