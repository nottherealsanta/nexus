"""Vectors from the Python functions Core uses. Run from nexus-core:
`uv run python crates/nx-base/tests/fixtures/generate.py`"""
import json
import math
import random
import struct
from datetime import UTC, datetime
from fnmatch import fnmatchcase
from pathlib import Path

from nexus.jsonenc import dumps
from nexus.net import is_public

every = "".join(map(chr, range(0, 0x80))) + "é—漢\u2028\u2029\ufeff\uffff😀\U0010ffff"
values = [
    None, True, False, 0, -1, 2**63 - 1, -(2**63), 2**64 - 1, "", every, [], {}, [[]], [{}],
    {"b": 1, "a": {"d": [1, 2.5, "é"], "c": None}, "é": "x", "😀": 1, "\uffff": 2, "A": []},
    [1e16, 1e15, 1e-7, 1e-6, 1e-5, 1e-4, -0.0, 0.0, 1.0, 100.0, 0.1, 1.5e300, 5e-324, 123456789.125],
    {"big": 2**64, "f": 1e16, "s": "é"}, [-(2**63) - 1, "é"], 10**40,
]
# Floats parsed from text that is not Python's own spelling.
raw = ['1E5', '[1.50, -0, 1e400]'.replace(', 1e400', ''), '{"x": 10e-1}']


def case(text):
    value = json.loads(text)
    return {
        "input": text,
        "dumps": dumps(value).decode(),
        "default": json.dumps(value),
        "compact": json.dumps(value, separators=(",", ":"), ensure_ascii=False),
        "sorted": json.dumps(value, sort_keys=True),
        "indent": json.dumps(value, indent=2),
    }


rng = random.Random(26)
floats = [1e16, 1e-7, -0.0, 1e22, 1e-5, 9999999999999998.0, 2.2250738585072014e-308]
floats += [struct.unpack("<d", rng.randbytes(8))[0] for _ in range(1500)]
floats += [rng.randint(-10**6, 10**6) * 10.0 ** rng.randint(-12, 22) for _ in range(1500)]
floats = [f for f in floats if math.isfinite(f)]

patterns = ["*", "?", "a*", "*.py", "a[bc]d", "a[!bc]d", "[a-c]*", "[]]", "[!]]", "[", "a[b", "*a*b*", "mcp_*",
            "[^a]", "a\\*", "[z-a]", "[-a]", "[a-]", "**", ""]
names = ["", "a", "abd", "aed", "b.py", "x/y.py", "]", "[", "a[b", "^", "\\", "a\\b", "-", "xaybz", "mcp_call",
         "A", "é", "a\nb"]

epochs = [0.0, 1.0, 951782399.9999999, 1767323045.5, 1767323045.0, 1767323045.123456, 1767323045.9996,
          4102444799.25]


def stamp(epoch):
    moment = datetime.fromtimestamp(epoch, UTC)
    return {
        "epoch": epoch,
        "seconds": moment.isoformat(timespec="seconds"),
        "z": moment.isoformat().replace("+00:00", "Z"),
        "millis": moment.isoformat(timespec="milliseconds").replace("+00:00", "Z"),
        "compact": moment.strftime("%Y%m%dT%H%M%SZ"),
    }


addresses = """0.0.0.0 1.1.1.1 8.8.8.8 10.1.2.3 100.63.255.255 100.64.0.1 127.0.0.1 169.254.169.254 172.15.0.1
172.16.0.1 192.0.0.8 192.0.0.9 192.0.0.171 192.0.2.1 192.88.99.1 192.168.1.1 198.18.0.1 198.51.100.1 203.0.113.1
224.0.0.1 239.1.1.1 240.0.0.1 255.255.255.255 :: ::1 ::2 ::ffff:8.8.8.8 ::ffff:10.0.0.1 64:ff9b::1 64:ff9b:1::1
100::1 2001::1 2001:1::1 2001:1::3 2001:3::1 2001:4:112::1 2001:20::1 2001:200::1 2001:db8::1 2002::1
2606:4700::1111 3fff::1 fc00::1 fd12::1 fe80::1 fec0::1 ff02::1""".split()

data = {
    "json": [case(json.dumps(v)) for v in values] + [case(t) for t in raw],
    "floats": [[str(struct.unpack("<Q", struct.pack("<d", f))[0]), repr(f), dumps(f).decode()] for f in floats],
    "fnmatch": [[n, p, fnmatchcase(n, p)] for n in names for p in patterns],
    "time": [stamp(e) for e in epochs],
    "public": [[a, is_public(a)] for a in addresses],
}
Path(__file__).with_name("vectors.json").write_text(json.dumps(data, separators=(",", ":")) + "\n")
