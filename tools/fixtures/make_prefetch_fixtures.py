#!/usr/bin/env python3
"""Generates synthetic prefetch files (SCCA version 30) for windows/Microsoft.Windows.Prefetch
(ADR 0039). Usage: make_prefetch_fixtures.py <catalog-dir>

LANTERNSVC.EXE MAM-compressed as on Windows 10 (XPRESS Huffman; this simple encoder
only writes literals with 8-bit codes, one table per 64 KiB block), CMD.EXE uncompressed.
All values are made up.
"""
import struct, sys
from datetime import datetime, timezone
from pathlib import Path

VOL = "\\VOLUME{01dc7f2e1a2b3c4d-5e6f7081}"


def ft(iso):
    dt = datetime.fromisoformat(iso).replace(tzinfo=timezone.utc)
    return int(dt.timestamp() * 10_000_000) + 116444736000000000


def scca(exe, hashv, runs, count, files):
    d = bytearray(0x130)
    struct.pack_into("<I", d, 0, 30)
    d[4:8] = b"SCCA"
    name = exe.encode("utf-16-le")[:58]
    d[0x10:0x10 + len(name)] = name
    struct.pack_into("<I", d, 0x4C, hashv)
    struct.pack_into("<I", d, 0x54, 0x130)  # metrics table: header with counter at 0xD0
    for i, t in enumerate(runs[:8]):
        struct.pack_into("<Q", d, 0x80 + 8 * i, ft(t))
    struct.pack_into("<I", d, 0xD0, count)
    names = "".join(f + "\0" for f in files).encode("utf-16-le")
    files_off = len(d)
    d += names
    while len(d) % 8:
        d += b"\0"
    vol_off = len(d)
    vpath = VOL.encode("utf-16-le") + b"\0\0"
    vol = bytearray(104)
    struct.pack_into("<IIQI", vol, 0, 104, len(VOL), ft("2026-09-18T09:58:00"), 0x5E6F7081)
    d += vol + vpath
    struct.pack_into("<IIIII", d, 0x64, files_off, len(names), vol_off, 1, len(d) - vol_off)
    struct.pack_into("<I", d, 0x0C, len(d))
    return bytes(d)


def xpress_literals(data):
    """XPRESS Huffman with literals only: all 256 byte values with code length 8 (code = byte value)."""
    out = bytearray()
    for start in range(0, len(data), 65536):
        block = data[start:start + 65536]
        out += bytes([0x88] * 128) + bytes(128)  # symbols 0..255: length 8, symbols 256..511: none
        bits = []
        for b in block:
            bits.extend((b >> (7 - i)) & 1 for i in range(8))
        bits.extend([0] * 32)  # padding for the decoder's look-ahead
        while len(bits) % 16:
            bits.append(0)
        for i in range(0, len(bits), 16):
            w = 0
            for bit in bits[i:i + 16]:
                w = (w << 1) | bit
            out += struct.pack("<H", w)
    return bytes(out)


def main():
    root = Path(sys.argv[1]) / "fixtures/Microsoft.Windows.Prefetch/seed/Windows/Prefetch"
    root.mkdir(parents=True, exist_ok=True)
    svc = scca("LANTERNSVC.EXE", 0x5A1E2D3C,
               ["2026-10-19T08:05:12", "2026-10-19T08:04:58"], 2,
               [f"{VOL}\\WINDOWS\\SYSTEM32\\NTDLL.DLL", f"{VOL}\\WINDOWS\\SYSTEM32\\LANTERNSVC.EXE",
                f"{VOL}\\WINDOWS\\SYSTEM32\\WS2_32.DLL"])
    mam = b"MAM\x04" + struct.pack("<I", len(svc)) + xpress_literals(svc)
    (root / "LANTERNSVC.EXE-5A1E2D3C.pf").write_bytes(mam)
    cmd = scca("CMD.EXE", 0x0BD30981,
               ["2026-10-19T08:04:55", "2026-10-19T07:30:10", "2026-10-18T19:02:44"], 7,
               [f"{VOL}\\WINDOWS\\SYSTEM32\\NTDLL.DLL", f"{VOL}\\WINDOWS\\SYSTEM32\\CMD.EXE"])
    (root / "CMD.EXE-0BD30981.pf").write_bytes(cmd)


if __name__ == "__main__":
    main()
