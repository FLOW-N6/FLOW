#!/usr/bin/env python3
"""Damaged copies of images for hardening tests (ADR 0065).

Each copy lives in its own, clearly labelled folder under the target folder
(default: ./hardening-damaged) with a README-DAMAGED.txt file naming source,
kind of damage, seed and offsets. The originals are only read.

    python3 -I tools/hardening/damage.py --seed-image <path> --name <short-name> [--only m1,m2]

Damage kinds (deterministic per seed):
  truncate-50 / truncate-97   truncated (missing rest, missing segments)
  bitflip-1e-6 / bitflip-1e-4 random bit flips per byte
  zero-head-1M                first MiB zeroed (boot sector, partition table, header)
  zero-zones                  20 zeroed zones of 1 MiB each
  ff-zones                    20 zones of 1 MiB each filled with 0xFF
  garbage-zones               40 zones of 64 KiB each with random data
  zero-quarter                second quarter zeroed (metadata in the middle of the volume)
  dup-zones                   20 zones of 1 MiB each copied to other places (self-references)
  shred-small                 one random sector every 4 KiB (very many small damages)
"""

import argparse
import datetime
import os
import random
import shutil
import sys

MIB = 1 << 20
DEFAULT_OUT = "hardening-damaged"

MUTATIONS = [
    "truncate-50",
    "truncate-97",
    "bitflip-1e-6",
    "bitflip-1e-4",
    "zero-head-1M",
    "zero-zones",
    "ff-zones",
    "garbage-zones",
    "zero-quarter",
    "dup-zones",
    "shred-small",
]


def zones(rng, size, count, length):
    if size <= length:
        return [(0, size)]
    return [(rng.randrange(0, size - length), length) for _ in range(count)]


def apply(path, mutation, rng, log):
    size = os.path.getsize(path)
    fd = os.open(path, os.O_RDWR)
    try:
        if mutation.startswith("truncate-"):
            keep = size * int(mutation.split("-")[1]) // 100
            os.ftruncate(fd, keep)
            log.append(f"truncated to {keep} of {size} bytes")
        elif mutation.startswith("bitflip-"):
            density = float(mutation.split("-", 1)[1])
            n = max(1, int(size * density))
            for _ in range(n):
                off = rng.randrange(0, size)
                b = os.pread(fd, 1, off)
                if b:
                    os.pwrite(fd, bytes([b[0] ^ (1 << rng.randrange(8))]), off)
            log.append(f"{n} bit flips (density {density})")
        elif mutation == "zero-head-1M":
            n = min(MIB, size)
            os.pwrite(fd, b"\0" * n, 0)
            log.append(f"bytes 0..{n} zeroed")
        elif mutation in ("zero-zones", "ff-zones"):
            fill = b"\0" if mutation == "zero-zones" else b"\xff"
            label = "0x00" if mutation == "zero-zones" else "0xFF"
            for off, ln in zones(rng, size, 20, MIB):
                os.pwrite(fd, fill * ln, off)
                log.append(f"{off}+{ln} {label}")
        elif mutation == "garbage-zones":
            for off, ln in zones(rng, size, 40, 64 << 10):
                os.pwrite(fd, rng.randbytes(ln), off)
                log.append(f"{off}+{ln} random")
        elif mutation == "zero-quarter":
            start, end = size // 4, size // 2
            off = start
            while off < end:
                n = min(8 * MIB, end - off)
                os.pwrite(fd, b"\0" * n, off)
                off += n
            log.append(f"{start}..{end} zeroed")
        elif mutation == "dup-zones":
            for (src, ln), (dst, _) in zip(zones(rng, size, 20, MIB), zones(rng, size, 20, MIB)):
                os.pwrite(fd, os.pread(fd, ln, src), dst)
                log.append(f"{src}+{ln} copied to {dst}")
        elif mutation == "shred-small":
            n = 0
            for off in range(rng.randrange(0, 4096) & ~511, size, 4096):
                os.pwrite(fd, rng.randbytes(min(512, size - off)), off)
                n += 1
            log.append(f"{n} sectors of 512 bytes every 4 KiB with random data")
        else:
            raise SystemExit(f"unknown damage kind: {mutation}")
    finally:
        os.close(fd)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--seed-image", required=True, help="original (only read)")
    ap.add_argument("--name", required=True, help="short name of the source, e.g. ntfs-e01")
    ap.add_argument("--out", default=DEFAULT_OUT)
    ap.add_argument("--only", default="", help="only these damage kinds (comma-separated)")
    ap.add_argument("--seed", type=int, default=1)
    a = ap.parse_args()
    src = os.path.abspath(a.seed_image)
    if not os.path.isfile(src):
        raise SystemExit(f"not found: {src}")
    if os.path.abspath(a.out) in src:
        raise SystemExit("source is inside the target folder")
    todo = [m for m in MUTATIONS if not a.only or m in a.only.split(",")]
    for m in todo:
        d = os.path.join(a.out, f"{a.name}__{m}__seed{a.seed}")
        target = os.path.join(d, os.path.basename(src))
        if os.path.isfile(os.path.join(d, "README-DAMAGED.txt")):
            print(f"exists: {d}")
            continue
        os.makedirs(d, exist_ok=True)
        print(f"{m}: {target}", flush=True)
        shutil.copyfile(src, target)
        rng = random.Random(f"{a.name}/{m}/{a.seed}")
        log = []
        apply(target, m, rng, log)
        with open(os.path.join(d, "README-DAMAGED.txt"), "w", encoding="utf-8") as f:
            f.write(
                "WARNING: DELIBERATELY DAMAGED TEST COPY – NOT EVIDENCE\n"
                "Purpose: FLOW hardening test (ADR 0065)\n"
                f"Created: {datetime.datetime.now().isoformat(timespec='seconds')}\n"
                f"Source (only read): {src}\n"
                f"Damage: {m}, seed {a.seed}\n"
                f"Size before: {os.path.getsize(src)}, after: {os.path.getsize(target)}\n\n"
                + "\n".join(log[:500])
                + ("\n…" if len(log) > 500 else "")
                + "\n"
            )
    return 0


if __name__ == "__main__":
    sys.exit(main())
