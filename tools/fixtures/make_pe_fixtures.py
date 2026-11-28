#!/usr/bin/env python3
"""Generates synthetic Windows programs (PE32+ without code, only header and version resource) for
windows/filesystem/renamed_executables (ADR 0054). Usage: make_pe_fixtures.py <catalog-dir>

`Windows/System32/Magnify.exe` carries the version resource of a command-line program
(OriginalFilename `kitecmd.exe`) – renamed; `Windows/System32/kitecmd.exe` is unchanged. All
names made up.
"""
import struct, sys
from pathlib import Path


def utf16z(s):
    return (s + "\0").encode("utf-16-le")


def pad4(b):
    while len(b) % 4:
        b.append(0)


def string_entry(out, key, val):
    pad4(out)
    start = len(out)
    v = utf16z(val)
    out += struct.pack("<HHH", 0, len(v) // 2, 1) + utf16z(key)
    pad4(out)
    out += v
    struct.pack_into("<H", out, start, len(out) - start)


def pe(original, description):
    f = bytearray(0x400)
    f[:2] = b"MZ"
    struct.pack_into("<I", f, 0x3C, 0x80)
    f[0x80:0x84] = b"PE\0\0"
    struct.pack_into("<HHIIIHH", f, 0x84, 0x8664, 1, 0, 0, 0, 240, 0x22)
    opt = 0x98
    struct.pack_into("<H", f, opt, 0x20B)
    struct.pack_into("<II", f, opt + 112 + 16, 0x1000, 0x200)
    sec = opt + 240
    f[sec:sec + 5] = b".rsrc"
    struct.pack_into("<IIII", f, sec + 8, 0x1000, 0x1000, 0x1000, 0x400)
    r = bytearray(0x60)
    for at, ident, target in [(0, 16, 0x80000018), (0x18, 1, 0x80000030), (0x30, 0x409, 0x48)]:
        struct.pack_into("<HII", r, at + 14, 1, ident, target)
    blob = bytearray(6) + utf16z("VS_VERSION_INFO")
    for k, v in [("CompanyName", "Kite Labs"), ("FileDescription", description), ("FileVersion", "1.2.0"),
                 ("InternalName", original.rsplit(".", 1)[0]), ("OriginalFilename", original),
                 ("ProductName", "Kite Tools")]:
        string_entry(blob, k, v)
    struct.pack_into("<II", r, 0x48, 0x1060, len(blob))
    return bytes(f + r + blob)


def main():
    d = Path(sys.argv[1]) / "fixtures/filesystem/seed/Windows/System32"
    d.mkdir(parents=True, exist_ok=True)
    (d / "Magnify.exe").write_bytes(pe("kitecmd.exe", "Kite Command Shell"))
    (d / "kitecmd.exe").write_bytes(pe("kitecmd.exe", "Kite Command Shell"))
    print("wrote", d)


if __name__ == "__main__":
    main()
