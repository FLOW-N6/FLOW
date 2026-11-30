#!/usr/bin/env python3
"""Canary scan for the self-tests of the desktop programs (ADR 0090 §6.4, ADR 0091 phase 9).

The self-tests run over a copy of a fixture in a folder whose name carries the marker
(`CANARY-7f3a`). Afterwards no file in the log folder may contain the marker or a fragment of it,
and the log folder must not be empty (otherwise the scan proves nothing).

Usage: python3 tools/canary_scan.py <log folder>
"""

from __future__ import annotations

import sys
from pathlib import Path

FRAGMENTS = ("CANARY", "7f3a")


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    logs = Path(sys.argv[1])
    files = [p for p in logs.rglob("*") if p.is_file()] if logs.is_dir() else []
    if not files:
        print(f"error: no diagnostic log in {logs}", file=sys.stderr)
        return 1
    bad = 0
    for f in files:
        text = f.read_bytes().decode("utf-8", "replace")
        for n, line in enumerate(text.splitlines(), 1):
            for frag in FRAGMENTS:
                if frag in line:
                    print(f"error: marker {frag!r} in {f}:{n}: {line[:300]}", file=sys.stderr)
                    bad += 1
    if bad:
        return 1
    print(f"ok: {len(files)} log files without the marker")
    return 0


if __name__ == "__main__":
    sys.exit(main())
