"""Regenerate all desktop (browsers, filesystem, OS logs) seed fixtures and seed ground truth (deterministic).

Usage: python3 tools/seedgen/desktop/run_all.py
Each module in this directory (except seedlib/run_all) defines PACKAGES and generate().
"""

import importlib
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(1, str(HERE.parent / "ios"))  # seedlib is shared

import seedlib  # noqa: E402


def main() -> None:
    for f in sorted(HERE.glob("*.py")):
        if f.stem in ("seedlib", "run_all"):
            continue
        mod = importlib.import_module(f.stem)
        mod.generate()
        for pkg in mod.PACKAGES:
            seedlib.write_truth(pkg)
        print(f"ok {f.stem}")


if __name__ == "__main__":
    main()
