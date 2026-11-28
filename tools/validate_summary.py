#!/usr/bin/env python3
"""Summarises the JSONL output of `flowN6 validate --json` as Markdown (issue text)."""
import json
import sys

failed = []
total = 0
for line in open(sys.argv[1], encoding="utf-8"):
    line = line.strip()
    if not line.startswith("{"):
        continue
    r = json.loads(line)
    total += 1
    if not r.get("passed", True):
        failed.append(r)
print(f"{len(failed)} of {total} description files failed.\n")
for r in failed:
    print(f"### `{r.get('id') or r.get('file')}`")
    for c in r.get("checks", []):
        if not c.get("passed"):
            for i in c.get("issues", [])[:10]:
                print(f"- **{c['check']}** {i.get('at', '')}: {i.get('message', '')}")
    print()
