#!/usr/bin/env python3
"""Generates a synthetic NTFS change journal ($UsnJrnl:$J, USN_RECORD_V2) for
windows/Microsoft.Windows.NTFS/usn_journal (ADR 0039). Usage: make_usn_fixtures.py <catalog-dir>

The file is named `$UsnJrnl_$J` (a `:` is not allowed in Windows file names); in the image the
stream is named `$UsnJrnl:$J`. 4 KiB of zeros at the start like the sparse start of a real journal. Values made up.
"""
import struct, sys
from datetime import datetime, timezone
from pathlib import Path


def ft(iso):
    dt = datetime.fromisoformat(iso).replace(tzinfo=timezone.utc)
    return int(dt.timestamp() * 10_000_000) + 116444736000000000


def main():
    out = bytearray(4096)
    docs = (5, 1, 9210, 3)  # (entry, sequence) of the file or folder
    events = [
        ("2026-10-19T08:04:10", 9341, 2, "tides.zip", 0x100),
        ("2026-10-19T08:04:10", 9341, 2, "tides.zip", 0x80000102),
        ("2026-10-19T08:04:12", 9341, 2, "tides.zip", 0x1000),
        ("2026-10-19T08:04:12", 9341, 2, "harbour.zip", 0x2000),
        ("2026-10-19T08:06:44", 9341, 2, "harbour.zip", 0x80000200),
    ]
    for when, entry, seq, name, reason in events:
        nb = name.encode("utf-16-le")
        length = (60 + len(nb) + 7) // 8 * 8
        rec = bytearray(length)
        struct.pack_into("<IHHQQQQIIIIHH", rec, 0, length, 2, 0, entry | (seq << 48), docs[2] | (docs[3] << 48),
                         len(out), ft(when), reason, 0, 0, 0x20, len(nb), 60)
        rec[60:60 + len(nb)] = nb
        out += rec
    p = Path(sys.argv[1]) / "fixtures/Microsoft.Windows.NTFS/seed/$Extend"
    p.mkdir(parents=True, exist_ok=True)
    (p / "$UsnJrnl_$J").write_bytes(bytes(out))


if __name__ == "__main__":
    main()
