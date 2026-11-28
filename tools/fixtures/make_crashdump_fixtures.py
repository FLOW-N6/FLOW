#!/usr/bin/env python3
"""Generates synthetic crash dumps for windows/Microsoft.Windows.CrashDumps (ADR 0053).
Usage: make_crashdump_fixtures.py <catalog-dir>

Kernel minidump: only the 4 KiB header DUMP_HEADER64 (rest empty). User minidump: header, directory,
ModuleList (one module), Exception, SystemInfo, MiscInfo. All values made up (user quorvin).
"""
import struct, sys
from datetime import datetime, timezone
from pathlib import Path


def ft(iso):
    dt = datetime.fromisoformat(iso).replace(tzinfo=timezone.utc)
    return int(dt.timestamp() * 10_000_000) + 116444736000000000


def unix(iso):
    return int(datetime.fromisoformat(iso).replace(tzinfo=timezone.utc).timestamp())


def kernel(code, params, when):
    h = bytearray(0x2000)
    h[:8] = b"PAGEDU64"
    struct.pack_into("<II", h, 8, 15, 19045)
    struct.pack_into("<II", h, 0x30, 0x8664, 4)
    struct.pack_into("<I", h, 0x38, code)
    struct.pack_into("<4Q", h, 0x40, *params)
    struct.pack_into("<Q", h, 0xFA8, ft(when))
    return bytes(h)


def user(exe, pid, created, when, code, addr):
    f = bytearray(0x400)
    f[:4] = b"MDMP"
    struct.pack_into("<IIIII", f, 4, 0xA793, 4, 32, 0, unix(when))
    streams = [(4, 112, 0x100), (6, 168, 0x180), (7, 56, 0x240), (15, 24, 0x280)]
    for i, (ty, size, rva) in enumerate(streams):
        struct.pack_into("<III", f, 32 + 12 * i, ty, size, rva)
    struct.pack_into("<I", f, 0x100, 1)
    struct.pack_into("<QIII", f, 0x104, 0x7FF600000000, 0x20000, 0, 0)
    struct.pack_into("<I", f, 0x104 + 20, 0x300)
    struct.pack_into("<II", f, 0x180, 7311, 0)
    struct.pack_into("<IIQQ", f, 0x188, code, 0, 0, addr)
    struct.pack_into("<HHHBBIII", f, 0x240, 9, 6, 0x9E0A, 8, 1, 10, 0, 19045)
    struct.pack_into("<IIII", f, 0x280, 24, 3, pid, unix(created))
    name = exe.encode("utf-16-le")
    struct.pack_into("<I", f, 0x300, len(name))
    f[0x304:0x304 + len(name)] = name
    return bytes(f)


def main():
    seed = Path(sys.argv[1]) / "fixtures/Microsoft.Windows.CrashDumps/seed"
    md = seed / "Windows/Minidump"
    md.mkdir(parents=True, exist_ok=True)
    (md / "101926-6011-01.dmp").write_bytes(kernel(0xD1, [0xFFFFF80012340000, 2, 0, 0xFFFFF80056780000], "2026-10-19T08:20:11"))
    (md / "101926-7022-01.dmp").write_bytes(kernel(0x3B, [0xC0000005, 0xFFFFF80011110000, 0xFFFF8000AAAA0000, 0], "2026-10-19T08:31:45"))
    cd = seed / "Users/quorvin/AppData/Local/CrashDumps"
    cd.mkdir(parents=True, exist_ok=True)
    (cd / "kites.exe.4242.dmp").write_bytes(
        user("C:\\Users\\quorvin\\AppData\\Local\\kites.exe", 4242, "2026-10-19T08:06:01", "2026-10-19T08:12:30", 0xC0000005, 0x7FF600001234))
    print("wrote", seed)


if __name__ == "__main__":
    main()
