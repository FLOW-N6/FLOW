#!/usr/bin/env python3
"""Reports seeds (status: seed) without verified_by whose seeded_at is older than N days.
With --create-issues one issue "Test device wanted" is created per package (via gh), unless one is already open."""
import argparse
import datetime
import os
import re
import subprocess

ap = argparse.ArgumentParser()
ap.add_argument("--days", type=int, default=90)
ap.add_argument("--create-issues", action="store_true")
ap.add_argument("--today", help="date for tests (YYYY-MM-DD)")
args = ap.parse_args()
today = datetime.date.fromisoformat(args.today) if args.today else datetime.date.today()

due = {}
for root, _, files in os.walk("catalog/descriptions"):
    for f in sorted(files):
        if not f.endswith(".yaml"):
            continue
        text = open(os.path.join(root, f), encoding="utf-8").read()
        if not re.search(r"^status:\s*seed\s*$", text, re.M) or re.search(r"^verified_by:", text, re.M):
            continue
        m = re.search(r"^seeded_at:\s*\"?(\d{4}-\d{2}-\d{2})", text, re.M)
        if not m:
            continue
        age = (today - datetime.date.fromisoformat(m.group(1))).days
        if age >= args.days:
            ident = re.search(r"^id:\s*(\S+)", text, re.M).group(1)
            platform, package, _ = ident.split("/", 2)
            due.setdefault(f"{platform}/{package}", []).append((ident, age))

for pkg, items in sorted(due.items()):
    print(f"{pkg}: {len(items)} seed(s) without verification, oldest {max(a for _, a in items)} days")
    if args.create_issues:
        title = f"Test device wanted: {pkg}"
        # check=True: if the query fails (network, token), the script aborts instead of creating another
        # issue on every run (empty output would otherwise mean “none open yet”). Issues opened before
        # the switch to English carry the German title; they count as open too.
        existing = "".join(subprocess.run(["gh", "issue", "list", "--state", "open", "--search", f'"{t}" in:title', "--json", "number"], capture_output=True, text=True, check=True).stdout.strip() for t in (title, f"Testgerät gesucht: {pkg}"))
        if existing.replace("[]", "") != "":
            continue
        body = "These description files are ported from public sources and not yet verified against real data:\n\n"
        body += "\n".join(f"- `{i}` (for {a} days)" for i, a in items)
        body += "\n\nIf you have a test device with the app: `flowN6 contribute` or `flowN6 share` + `flowN6 verify` (see CONTRIBUTING.md)."
        subprocess.run(["gh", "issue", "create", "--title", title, "--label", "testgeraet-gesucht", "--body", body], check=True)
