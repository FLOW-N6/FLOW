#!/usr/bin/env python3
"""Hardening sweep (ADR 0065): every damaged image through Imager, processing and opening.

For every folder under `--damaged` (from damage.py) and optionally the undamaged originals:
  1. Imager:     `flowN6 image create <image> --out …/conv --format e01` (the conversion reads the whole
                 image through the same container readers; unreadable ranges → zeros + list)
  2. Processing: `flowN6 run --image <image> --out …/case.db` (supervised, with restart)
  3. Open:       `flowN6 export --format jsonl` reads the whole case; plus SQLite integrity check
Per step: exit code, duration, crashes/restarts (stderr), sweep time limit. Result per image
in `<results>/<name>/sweep.json`, overall summary in `<results>/sweep-summary.jsonl` and on stdout.

A step “passes” if it ends regularly (exit 0; for run also 2 = strict errors do not occur here
anyway) and no sweep time limit applies. Errors in data are allowed and listed in errors.jsonl.

    python3 -I tools/hardening/sweep.py --flown6 target/release/flowN6 --catalog catalog
"""

import argparse
import json
import os
import sqlite3
import subprocess
import sys
import time

DAMAGED = "hardening-damaged"
RESULTS = "hardening-results"
IMAGE_EXT = (".e01", ".tar", ".raw", ".dd", ".img", ".aff4", ".vmdk", ".vhd", ".vhdx", ".zip", ".ad1", ".dmg", ".iso")


def find_image(d):
    for n in sorted(os.listdir(d)):
        if n.lower().endswith(IMAGE_EXT) and os.path.isfile(os.path.join(d, n)):
            return os.path.join(d, n)
    return None


def step(name, cmd, timeout, cwd, log_path, env):
    t = time.time()
    with open(log_path, "wb") as log:
        try:
            p = subprocess.run(cmd, cwd=cwd, stdout=log, stderr=subprocess.STDOUT, timeout=timeout, env=env)
            code = p.returncode
            timed_out = False
        except subprocess.TimeoutExpired:
            code = None
            timed_out = True
    secs = round(time.time() - t, 1)
    text = open(log_path, "rb").read().decode("utf-8", "replace")
    crashes = text.count("Processing crashed")
    return {
        "step": name,
        "exit": code,
        "seconds": secs,
        "gaveUp": "Processing abandoned" in text,
        "crashes": crashes,
        "passed": (code == 0) and not timed_out,
        "tail": text[-1500:] if code != 0 or timed_out else "",
    }


def errors_summary(case):
    p = os.path.join(os.path.dirname(case), "errors.jsonl")
    if not os.path.isfile(p):
        return None
    last = None
    with open(p, encoding="utf-8", errors="replace") as f:
        for line in f:
            try:
                v = json.loads(line)
            except ValueError:
                continue
            if v.get("type") == "summary":
                last = v
    return last


def integrity(case):
    try:
        con = sqlite3.connect(f"file:{case}?mode=ro", uri=True)
        r = con.execute("PRAGMA quick_check").fetchone()[0]
        n = con.execute("SELECT count(*) FROM artifacts").fetchone()[0]
        con.close()
        return {"quickCheck": r, "artifacts": n}
    except Exception as e:  # noqa: BLE001 – every exception is a finding
        return {"error": str(e)}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--flown6", required=True)
    ap.add_argument("--catalog", required=True)
    ap.add_argument("--damaged", default=DAMAGED)
    ap.add_argument("--results", default=RESULTS)
    ap.add_argument("--originals", nargs="*", default=[], help="name=path: undamaged comparison runs")
    ap.add_argument("--filter", default="", help="only folders containing this substring")
    ap.add_argument("--timeout", type=int, default=4 * 3600, help="seconds per step")
    ap.add_argument("--skip-imager", action="store_true")
    ap.add_argument("--redo", action="store_true")
    a = ap.parse_args()
    flown6 = os.path.abspath(a.flown6)
    catalog = os.path.abspath(a.catalog)
    os.makedirs(a.results, exist_ok=True)
    env = dict(os.environ)
    env.pop("FLOWN6_NO_ISOLATION", None)
    env["FLOWN6_CONFIG_DIR"] = os.path.join(a.results, "_konfig")
    todo = []
    for o in a.originals:
        name, path = o.split("=", 1)
        todo.append((f"{name}__ORIGINAL", path))
    if os.path.isdir(a.damaged):
        for n in sorted(os.listdir(a.damaged)):
            d = os.path.join(a.damaged, n)
            img = find_image(d) if os.path.isdir(d) else None
            if img:
                todo.append((n, img))
    todo = [t for t in todo if a.filter in t[0]]
    summary_path = os.path.join(a.results, "sweep-summary.jsonl")
    failed = 0
    for name, img in todo:
        out = os.path.join(a.results, name)
        rec_path = os.path.join(out, "sweep.json")
        if os.path.isfile(rec_path) and not a.redo:
            print(f"skipped (exists): {name}")
            continue
        os.makedirs(out, exist_ok=True)
        rec = {"name": name, "image": img, "steps": []}
        print(f"== {name}", flush=True)
        if not a.skip_imager and img.lower().endswith((".e01", ".raw", ".dd", ".img", ".aff4", ".vmdk", ".vhd", ".vhdx")):
            for ext in (".E01", ".E02", ".E03", ".json", ".log", ".map"):
                p = os.path.join(out, "conv" + ext)
                if os.path.exists(p):
                    os.remove(p)
            rec["steps"].append(
                step(
                    "imager",
                    [flown6, "image", "create", img, "--out", os.path.join(out, "conv"), "--format", "e01", "--hash", "none"],
                    a.timeout,
                    out,
                    os.path.join(out, "imager.log"),
                    env,
                )
            )
        case = os.path.join(out, "case.db")
        rec["steps"].append(
            step(
                "processing",
                [flown6, "run", "--image", img, "--catalog", catalog, "--out", case, "--overwrite"],
                a.timeout,
                out,
                os.path.join(out, "processing.log"),
                env,
            )
        )
        rec["errors"] = errors_summary(case)
        if os.path.isfile(case):
            rec["case"] = integrity(case)
            rec["steps"].append(
                step(
                    "open",
                    [flown6, "export", "--format", "jsonl", "--overwrite", "--out", os.path.join(out, "export.jsonl"), case],
                    a.timeout,
                    out,
                    os.path.join(out, "open.log"),
                    env,
                )
            )
            try:
                os.remove(os.path.join(out, "export.jsonl"))
            except OSError:
                pass
        rec["passed"] = all(s["passed"] for s in rec["steps"]) and os.path.isfile(case)
        failed += 0 if rec["passed"] else 1
        with open(rec_path, "w", encoding="utf-8") as f:
            json.dump(rec, f, ensure_ascii=False, indent=1)
        with open(summary_path, "a", encoding="utf-8") as f:
            f.write(json.dumps({k: rec[k] for k in ("name", "passed", "errors")} | {
                "steps": {s["step"]: [s["exit"], s["seconds"], s["crashes"]] for s in rec["steps"]},
                "artifacts": (rec.get("case") or {}).get("artifacts"),
            }, ensure_ascii=False) + "\n")
        steps = ", ".join(f"{s['step']}={'ok' if s['passed'] else 'FAIL'}({s['seconds']}s,{s['crashes']} crashes)" for s in rec["steps"])
        print(f"   {'OK ' if rec['passed'] else 'FAIL'} {steps}; errors {((rec['errors'] or {}).get('total'))}", flush=True)
    print(f"done: {len(todo)} images, {failed} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
