#!/usr/bin/env python3
"""Reads changed paths (fixtures, ground truth, .ksy) from stdin and prints the description files
that refer to them. Plain text search in the YAML files, no execution."""
import os
import sys

changed = [l.strip().removeprefix("catalog/") for l in sys.stdin if l.strip()]
if not changed:
    sys.exit(0)
for root, _, files in os.walk("catalog/descriptions"):
    for f in sorted(files):
        if not f.endswith(".yaml"):
            continue
        p = os.path.join(root, f)
        text = open(p, encoding="utf-8").read()
        for c in changed:
            # fixture directory (fixtures/<pkg>/<ver>/…) or exact file.
            parts = c.split("/")
            prefix = "/".join(parts[:3]) + "/" if parts[0] == "fixtures" and len(parts) > 3 else c
            if prefix in text or c in text:
                print(p)
                break
