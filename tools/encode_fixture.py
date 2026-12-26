#!/usr/bin/env python3
"""Encodes synthetic test files that virus scanners remove from disk (ADR 0055, addendum).

The web shell samples of the catalog are harmless test files, but a scanner deletes them in plain
text. Like a malware sample in a password-protected ZIP they are stored encoded, with an open note
and the key in the same file: <path>.flown6-fixture.json. `flowN6 validate` and `flowN6 sample`
decode them in memory. The content is read from git or stdin and never written in plain text.

  tools/encode_fixture.py [--rev REV] <repo path>…       from git (`git show REV:<path>`)
  tools/encode_fixture.py --stdin <repo path>            a new file, content on stdin
  tools/encode_fixture.py --show <encoded file>          print the content to stdout

Format: see crates/flown6-catalog/src/fixture.rs.
"""
import argparse
import hashlib
import json
import secrets
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SUFFIX = ".flown6-fixture.json"
FORMAT = "flown6-encoded-fixture-1"
NOTE = (
    "Synthetic, harmless test file of the FLOW catalog, encoded because virus scanners delete it "
    "in plain text. Not a secret: the key is in this file, content = data XOR SHA-256(key || block "
    "number as 8 bytes little endian). Show it with tools/encode_fixture.py --show."
)


def crypt(key: bytes, data: bytes) -> bytes:
    out = bytearray()
    for n in range(0, len(data), 32):
        stream = hashlib.sha256(key + (n // 32).to_bytes(8, "little")).digest()
        out += bytes(a ^ b for a, b in zip(data[n : n + 32], stream))
    return bytes(out)


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--rev", default="HEAD")
    ap.add_argument("--stdin", action="store_true")
    ap.add_argument("--show", action="store_true")
    ap.add_argument("path", nargs="+")
    a = ap.parse_args()
    if a.stdin and len(a.path) != 1:
        ap.error("--stdin takes one path")
    for path in a.path:
        if a.show:
            e = json.loads(Path(path).read_text(encoding="utf-8"))
            sys.stdout.buffer.write(crypt(bytes.fromhex(e["key"]), bytes.fromhex(e["data"])))
            continue
        if a.stdin:
            data = sys.stdin.buffer.read()
        else:
            data = subprocess.run(
                ["git", "show", f"{a.rev}:{path}"], cwd=ROOT, check=True, stdout=subprocess.PIPE
            ).stdout
        key = secrets.token_bytes(32)
        e = {
            "format": FORMAT,
            "note": NOTE,
            "key": key.hex(),
            "sha256": hashlib.sha256(data).hexdigest(),
            "size": len(data),
            "data": crypt(key, data).hex(),
        }
        out = ROOT / (path + SUFFIX)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_bytes((json.dumps(e, indent=2) + "\n").encode())
        print(out.relative_to(ROOT).as_posix())


if __name__ == "__main__":
    main()
