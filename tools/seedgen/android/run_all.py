"""Run every Android seed-fixture generator in this directory (deterministic, stdlib only).

Usage: python3 tools/seedgen/android/run_all.py
Each generator is a module `<package>.py` with a `main()` that writes its fixtures.
"""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent


def main() -> int:
    failed = []
    scripts = sorted(p for p in HERE.glob("*.py") if not p.name.startswith("_") and p.name != "run_all.py")
    for s in scripts:
        r = subprocess.run([sys.executable, str(s)], cwd=HERE)
        if r.returncode != 0:
            failed.append(s.name)
    print(f"{len(scripts)} generators, {len(failed)} failed{': ' + ', '.join(failed) if failed else ''}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
