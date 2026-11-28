#!/usr/bin/env python3
"""Synthetic UsrClass.dat with a BagMRU tree (ShellBags, ADR 0044) and ground truth.
Usage: make_shellbags_fixtures.py <catalog-dir>

Builds shell items (drive 0x2F, directory 0x31 with Unicode name in the BEEF0004 block, network location
0x41) and stores them in the BagMRU tree. Values made up (quorvin, documentation addresses). Hive writer
from make_registry_fixtures.py.
"""
import json
import struct
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from make_registry_fixtures import Writer, val, REG_BINARY, REG_DWORD  # noqa: E402


def drive(letter):
    body = bytes([0x2F]) + f"{letter}:\\\0".encode("latin-1")
    return struct.pack("<H", len(body) + 2) + body


def network(path):
    body = bytes([0x41, 0, 0]) + (path + "\0").encode("latin-1")
    return struct.pack("<H", len(body) + 2) + body


def directory(name):
    short = (name.upper()[:8] + "\0").encode("latin-1")
    hdr = bytes([0x31, 0]) + bytes(10)           # class + unknown + size(4)+dosdate(4)+attr(2); name from offset 14
    blk = struct.pack("<H", 0) + struct.pack("<H", 8) + struct.pack("<I", 0xBEEF0004)
    blk += bytes(4) + bytes(4) + struct.pack("<H", 8)   # created, accessed, version 8
    blk += bytes(2) + bytes(8) + bytes(4)                # unknown + MFT + unknown (v>=8)
    blk += name.encode("utf-16-le") + b"\0\0"
    body = hdr + short + blk
    return struct.pack("<H", len(body) + 2) + body


def slot(n):
    return val("NodeSlot", REG_DWORD, n)


def main():
    cat = Path(sys.argv[1])
    W = "2026-10-19T08:00:00"
    # BagMRU tree.
    bagmru = (
        [val("0", REG_BINARY, drive("C")), val("1", REG_BINARY, network("\\\\192.0.2.50\\share")), slot(0)],
        [
            ("0", [val("0", REG_BINARY, directory("Secret")), slot(1)],
                  [("0", [slot(2)], [], W)], W),
            ("1", [val("0", REG_BINARY, directory("loot")), slot(3)],
                  [("0", [slot(4)], [], W)], W),
        ],
        W,
    )
    tree = (
        [],
        [("Local Settings", [], [
            ("Software", [], [
                ("Microsoft", [], [
                    ("Windows", [], [
                        ("Shell", [], [("BagMRU", bagmru[0], bagmru[1], W)], W),
                    ], W),
                ], W),
            ], W),
        ], W)],
        W,
    )
    out = cat / "fixtures/Microsoft.Windows.Shellbags/seed/Users/quorvin/AppData/Local/Microsoft/Windows/UsrClass.dat"
    Writer(W).write(out, "ROOT", tree)
    print("wrote", out)

    truth = [
        {"artifact": "windows/Microsoft.Windows.Shellbags/shellbags",
         "match": {"path": "C:\\Secret"}, "expect": {"name": "Secret"}, "origin": "synthesized"},
        {"artifact": "windows/Microsoft.Windows.Shellbags/shellbags",
         "match": {"path": "192.0.2.50\\share\\loot"}, "expect": {"name": "loot"}, "origin": "synthesized"},
    ]
    td = cat / "truth/Microsoft.Windows.Shellbags/seed"
    td.mkdir(parents=True, exist_ok=True)
    with (td / "truth.jsonl").open("w") as f:
        for t in truth:
            f.write(json.dumps(t, ensure_ascii=False) + "\n")
    print("wrote", td / "truth.jsonl")


if __name__ == "__main__":
    main()
