#!/usr/bin/env python3
"""Generates the synthetic recycle bin fixtures ($I version 1 and 2, $R) for
windows/Microsoft.Windows.RecycleBin. Usage: make_recycle_fixtures.py <catalog-dir>
All values are made up; the SID is recognisably synthetic."""
import struct, sys
from datetime import datetime, timezone
from pathlib import Path

SID = "S-1-5-21-1000000001-1000000002-1000000003-1001"

def filetime(iso):
    dt = datetime.fromisoformat(iso).replace(tzinfo=timezone.utc)
    return (int(dt.timestamp()) + 11644473600) * 10_000_000

def i_v2(size, iso, path):
    p = (path + "\0").encode("utf-16-le")
    return struct.pack("<QQQI", 2, size, filetime(iso), len(path) + 1) + p

def i_v1(size, iso, path):
    p = path.encode("utf-16-le").ljust(520, b"\0")
    assert len(p) == 520
    return struct.pack("<QQQ", 1, size, filetime(iso)) + p

def main():
    root = Path(sys.argv[1]) / "fixtures/Microsoft.Windows.RecycleBin/seed/$Recycle.Bin" / SID
    root.mkdir(parents=True, exist_ok=True)
    r1 = b"Lantern festival checklist: kites, tide table, paper boats.\r\n"
    r2 = b"Tide notes for the harbour walk (synthetic test content).\r\n"
    files = {
        # Windows 10+: version 2, $R present
        "$IQ7KZ2A.txt": i_v2(len(r1), "2026-10-20T14:03:12", r"C:\Users\quorvin\Documents\lanterns.txt"),
        "$RQ7KZ2A.txt": r1,
        # Windows 10+: version 2, non-ASCII in the path, $R missing
        "$IM3T8XB.pdf": i_v2(48213, "2026-10-21T08:15:40", "C:\\Users\\quorvin\\Desktop\\Gez\u00e4hlte Drachen \u2013 Liste.pdf"),
        # Vista-8.1: version 1 (path fixed 520 bytes), $R present
        "$IB5N1WC.txt": i_v1(len(r2), "2026-10-19T19:30:05", r"D:\Archive\tides-old.txt"),
        "$RB5N1WC.txt": r2,
    }
    for name, data in files.items():
        (root / name).write_bytes(data)
        print(name, len(data))

main()
