#!/usr/bin/env python3
"""Synthetic SYSTEM hive with AppCompatCache (ShimCache, ADR 0044) and ground truth.
Usage: make_shimcache_fixtures.py <catalog-dir>

Builds a small regf hive with `ControlSet001\\Control\\Session Manager\\AppCompatCache` and an
`AppCompatCache` value in Windows 10 format (`10ts` entries). Values made up (quorvin,
documentation addresses). The hive writer comes from make_registry_fixtures.py.
"""
import json
import struct
import sys
from datetime import datetime, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from make_registry_fixtures import Writer as HiveWriter, val, REG_BINARY  # noqa: E402


def ft(iso):
    dt = datetime.fromisoformat(iso).replace(tzinfo=timezone.utc)
    return int(dt.timestamp() * 10_000_000) + 116444736000000000


def win10_entry(path, mtime_iso):
    p = path.encode("utf-16-le")
    ce = struct.pack("<H", len(p)) + p + struct.pack("<Q", ft(mtime_iso)) + struct.pack("<I", 0)
    return b"10ts" + b"\0\0\0\0" + struct.pack("<I", len(ce)) + ce


def appcompatcache(entries):
    blob = bytearray(0x34)
    blob[0] = 0x34  # header length Windows 10.
    for path, t in entries:
        blob += win10_entry(path, t)
    return bytes(blob)


def main():
    cat = Path(sys.argv[1])
    entries = [
        ("\\??\\C:\\Users\\quorvin\\Downloads\\harvester.exe", "2026-10-18T07:01:14"),
        ("\\??\\\\\\192.0.2.50\\share\\tools\\mimikatz.exe", "2026-10-18T07:05:30"),
        ("\\??\\C:\\Windows\\System32\\cmd.exe", "2019-12-07T09:14:52"),
    ]
    hive = HiveWriter("2026-10-19T08:00:00")
    tree = (
        [],  # root values
        [("ControlSet001", [], [
            ("Control", [], [
                ("Session Manager", [], [
                    ("AppCompatCache",
                     [val("AppCompatCache", REG_BINARY, appcompatcache(entries))],
                     [], "2026-10-19T08:00:00"),
                ], "2026-10-19T08:00:00"),
            ], "2026-10-19T08:00:00"),
        ], "2026-10-19T08:00:00")],
        "2026-10-19T08:00:00",
    )
    out = cat / "fixtures/Microsoft.Windows.Shimcache/seed/Windows/System32/config/SYSTEM"
    hive.write(out, "ROOT", tree)
    print("wrote", out)

    truth = [
        {"artifact": "windows/Microsoft.Windows.Shimcache/appcompatcache",
         "match": {"position": 0},
         "expect": {"path": "\\??\\C:\\Users\\quorvin\\Downloads\\harvester.exe",
                    "timestamp": "2026-10-18T07:01:14Z"},
         "origin": "synthesized"},
        {"artifact": "windows/Microsoft.Windows.Shimcache/appcompatcache",
         "match": {"position": 2},
         "expect": {"path": "\\??\\C:\\Windows\\System32\\cmd.exe"},
         "origin": "synthesized"},
    ]
    td = cat / "truth/Microsoft.Windows.Shimcache/seed"
    td.mkdir(parents=True, exist_ok=True)
    with (td / "truth.jsonl").open("w") as f:
        for t in truth:
            f.write(json.dumps(t, ensure_ascii=False) + "\n")
    print("wrote", td / "truth.jsonl")


if __name__ == "__main__":
    main()
