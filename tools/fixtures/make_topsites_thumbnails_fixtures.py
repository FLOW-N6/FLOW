#!/usr/bin/env python3
"""Chromium “Top Sites” before ~2019 (table `thumbnails` instead of `top_sites`, ADR 0059): derived from the
first Top Sites fixture of every desktop description (copy, table renamed, URLs on example.net,
so that the ground truth stays unique). Enters fixture, ground truth and variant into the
descriptions. Usage: make_topsites_thumbnails_fixtures.py <catalog-dir>.
"""
import json, re, shutil, sqlite3, sys
from pathlib import Path

VARIANT = '''    - name: thumbnails                        # before ~2019: table thumbnails (same columns)
      requires: { thumbnails: [url, url_rank] }
      query: "SELECT url, url_rank, title, redirects FROM thumbnails ORDER BY url_rank"
'''


def main():
    cat = Path(sys.argv[1])
    for d in sorted(cat.glob("descriptions/*/*/top_sites.yaml")):
        if d.parts[-3] == "android":
            continue
        s = d.read_text()
        art = re.search(r"^id: (\S+)$", s, re.M).group(1)
        fx = re.search(r"^fixtures:\n  - \"?([^\"\n]+)\"?$", s, re.M).group(1)
        tr = re.search(r"^ground_truth:\n  - (\S+)$", s, re.M).group(1)
        src = cat / fx
        parts = Path(fx).parts  # fixtures/<pkg>/<var>/...
        dst_rel = Path(parts[0], parts[1], "v2018ts", *parts[3:])
        dst = cat / dst_rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dst)
        db = sqlite3.connect(dst)
        db.execute("ALTER TABLE top_sites RENAME TO thumbnails")
        cols = [r[1] for r in db.execute("PRAGMA table_info(thumbnails)")]
        if "redirects" not in cols:
            db.execute("ALTER TABLE thumbnails ADD COLUMN redirects TEXT")
        db.execute("UPDATE thumbnails SET url = replace(url, 'example.org', 'example.net')")
        db.commit(); db.execute("VACUUM"); db.close()
        out = []
        for line in (cat / tr).read_text().splitlines():
            r = json.loads(line)
            if r["artifact"] != art:
                continue
            r = json.loads(json.dumps(r).replace("example.org", "example.net"))
            out.append(r)
        tdst = cat / "truth" / parts[1] / "v2018ts" / "truth.jsonl"
        tdst.parent.mkdir(parents=True, exist_ok=True)
        existing = [l for l in (tdst.read_text().splitlines() if tdst.exists() else []) if json.loads(l)["artifact"] != art]
        tdst.write_text("".join(l + "\n" for l in existing) + "".join(json.dumps(r) + "\n" for r in out))
        if "name: thumbnails" not in s:
            s = s.replace("\nfields:\n", "\n" + VARIANT.rstrip("\n") + "\nfields:\n", 1) if s.find("\nfields:\n") > s.find("variants:") > 0 else s
            s = re.sub(r"(^fixtures:\n(?:  - .*\n)+)", lambda m: m.group(1) + f'  - "{dst_rel.as_posix()}"\n', s, count=1, flags=re.M)
            s = re.sub(r"(^ground_truth:\n(?:  - .*\n)+)", lambda m: m.group(1) + f"  - truth/{parts[1]}/v2018ts/truth.jsonl\n", s, count=1, flags=re.M)
            s = re.sub(r"^version: (\d+)$", lambda m: f"version: {int(m.group(1)) + 1}", s, count=1, flags=re.M)
            d.write_text(s)


main()
