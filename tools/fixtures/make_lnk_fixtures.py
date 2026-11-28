#!/usr/bin/env python3
"""Generates synthetic shortcuts (.lnk) and a jump list (.automaticDestinations-ms) for
windows/Microsoft.Windows.Shell (ADR 0039). Usage: make_lnk_fixtures.py <catalog-dir>

Shell links per [MS-SHLLINK] (LinkInfo with local path or network share, strings in
UTF-16, tracker block), jump list as compound file per [MS-CFB] (sectors 512, mini sectors 64)
with the link streams and a DestList stream version 4. All values are made up.
"""
import struct, sys
from datetime import datetime, timezone
from pathlib import Path

CLSID = bytes([0x01, 0x14, 0x02, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46])


def ft(iso):
    dt = datetime.fromisoformat(iso).replace(tzinfo=timezone.utc)
    return int(dt.timestamp() * 10_000_000) + 116444736000000000


def lnk(target=None, share=None, suffix="", workdir=None, args=None, machine="kite1",
        serial=0x1A2B3C4D, times=("2026-10-01T09:00:00",) * 3, size=0):
    flags = 0x02 | 0x80 | (0x10 if workdir else 0) | (0x20 if args else 0)
    h = bytearray(76)
    struct.pack_into("<I", h, 0, 0x4C)
    h[4:20] = CLSID
    struct.pack_into("<II", h, 20, flags, 0x20)
    struct.pack_into("<QQQI", h, 28, ft(times[0]), ft(times[1]), ft(times[2]), size)
    struct.pack_into("<I", h, 60, 1)
    # LinkInfo
    hdr = 28
    body = bytearray()
    if target:
        vol = struct.pack("<IIII", 17, 3, serial, 16) + b"\0"
        vol_off = hdr
        base_off = hdr + len(vol)
        body += vol + target.encode("latin-1") + b"\0"
        suf_off = hdr + len(body)
        body += suffix.encode("latin-1") + b"\0"
        li = struct.pack("<IIIIIII", hdr + len(body), hdr, 1, vol_off, base_off, 0, suf_off) + body
    else:
        name = share.encode("latin-1") + b"\0"
        cnr = struct.pack("<IIIII", 20 + len(name), 0x2, 20, 0, 0x20000) + name
        net_off = hdr
        body += cnr
        suf_off = hdr + len(body)
        body += suffix.encode("latin-1") + b"\0"
        li = struct.pack("<IIIIIII", hdr + len(body), hdr, 2, 0, 0, net_off, suf_off) + body
    out = bytes(h) + li
    for s in (workdir, args):
        if s:
            out += struct.pack("<H", len(s)) + s.encode("utf-16-le")
    tr = bytearray(96)
    struct.pack_into("<II", tr, 0, 96, 0xA0000003)
    struct.pack_into("<II", tr, 8, 88, 0)
    tr[16:16 + len(machine)] = machine.encode("latin-1")
    return out + bytes(tr) + b"\0\0\0\0"


def destlist(entries):
    """entries: [(number, path, access time, count)] – version 4."""
    out = bytearray(32)
    struct.pack_into("<IIIIII", out, 0, 4, len(entries), 0, 0x40400000, len(entries), 0)
    for num, path, when, count in entries:
        e = bytearray(130)
        e[72:72 + 5] = b"kite1"
        struct.pack_into("<Q", e, 88, num)
        struct.pack_into("<f", e, 96, 1.0)
        struct.pack_into("<Q", e, 100, ft(when))
        struct.pack_into("<I", e, 108, 0xFFFFFFFF)
        struct.pack_into("<I", e, 112, 0xFFFFFFFF)
        struct.pack_into("<I", e, 116, count)
        struct.pack_into("<H", e, 128, len(path))
        out += e + path.encode("utf-16-le") + b"\0\0\0\0"
    return bytes(out)


def cfb(streams):
    """Compound file (version 3) with small streams in the mini stream. streams: [(name, bytes)]."""
    SS, MS = 512, 64
    mini = bytearray()
    starts = []
    for _, data in streams:
        starts.append(len(mini) // MS)
        mini += data + bytes((-len(data)) % MS)
    nmini = len(mini) // MS
    minifat = []
    for i, (_, data) in enumerate(streams):
        n = max(1, (len(data) + MS - 1) // MS)
        for k in range(n):
            minifat.append(starts[i] + k + 1 if k + 1 < n else 0xFFFFFFFE)
    minifat_b = b"".join(struct.pack("<I", x) for x in minifat)
    minifat_b += b"\xff" * ((-len(minifat_b)) % SS)
    entries = [("Root Entry", 5, 0, 0)] + [(n, 2, starts[i], len(d)) for i, (n, d) in enumerate(streams)]
    dirb = bytearray()
    for i, (name, ty, start, size) in enumerate(entries):
        e = bytearray(128)
        nb = name.encode("utf-16-le") + b"\0\0"
        e[:len(nb)] = nb
        struct.pack_into("<HBB", e, 64, len(nb), ty, 1)
        left, right, child = 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF
        if i == 0:
            child = 1 if len(entries) > 1 else 0xFFFFFFFF
        elif i + 1 < len(entries):
            right = i + 1
        struct.pack_into("<III", e, 68, left, right, child)
        struct.pack_into("<IQ", e, 116, start, size)
        dirb += e
    dirb += bytes((-len(dirb)) % SS)
    mini_c = bytes(mini) + bytes((-len(mini)) % SS)
    # Sectors: 0 FAT, then directory, MiniFAT, mini stream container
    n_dir, n_mf, n_mc = len(dirb) // SS, len(minifat_b) // SS, len(mini_c) // SS
    fat = [0xFFFFFFFD]
    def chain(first, n):
        return [first + k + 1 if k + 1 < n else 0xFFFFFFFE for k in range(n)]
    d0 = 1
    fat += chain(d0, n_dir)
    m0 = d0 + n_dir
    fat += chain(m0, n_mf)
    c0 = m0 + n_mf
    fat += chain(c0, n_mc)
    fat += [0xFFFFFFFF] * (SS // 4 - len(fat))
    assert len(fat) == SS // 4
    # Root entry: start and size of the mini stream container
    struct.pack_into("<IQ", dirb, 116, c0 if n_mc else 0xFFFFFFFE, len(mini))
    hdr = bytearray(512)
    hdr[:8] = bytes([0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1])
    struct.pack_into("<HHHHH", hdr, 24, 0x3E, 3, 0xFFFE, 9, 6)
    struct.pack_into("<IIIIIIIII", hdr, 40, 0, 1, d0, 0, 4096, m0, n_mf, 0xFFFFFFFE, 0)
    for i in range(109):
        struct.pack_into("<I", hdr, 76 + 4 * i, 0 if i == 0 else 0xFFFFFFFF)
    return bytes(hdr) + b"".join(struct.pack("<I", x) for x in fat) + bytes(dirb) + minifat_b + mini_c


def main():
    root = Path(sys.argv[1]) / "fixtures/Microsoft.Windows.Shell/seed/Users/quorvin/AppData/Roaming/Microsoft/Windows"
    recent = root / "Recent"
    (recent / "AutomaticDestinations").mkdir(parents=True, exist_ok=True)
    tides = lnk(target="C:\\Users\\quorvin\\Documents\\tides.xlsx", workdir="C:\\Users\\quorvin\\Documents",
                times=("2026-10-10T07:00:00", "2026-10-19T08:04:30", "2026-10-18T16:12:00"), size=48213)
    (recent / "tides.xlsx.lnk").write_bytes(tides)
    drop = lnk(share="\\\\192.0.2.77\\drop", suffix="tides.xlsx", machine="kite1",
               times=("2026-10-19T08:05:00", "2026-10-19T08:05:00", "2026-10-19T08:05:00"), size=48213)
    (recent / "drop.lnk").write_bytes(drop)
    startup = root / "Start Menu/Programs/Startup"
    startup.mkdir(parents=True, exist_ok=True)
    (startup / "kites.lnk").write_bytes(lnk(target="C:\\Users\\quorvin\\AppData\\Local\\kites.exe", args="-hidden",
                                            workdir="C:\\Users\\quorvin\\AppData\\Local", size=9216))
    jl = cfb([
        ("1", lnk(target="C:\\Users\\quorvin\\Documents\\harbour-walk.txt", size=120)),
        ("2", lnk(target="C:\\Users\\quorvin\\Desktop\\lanterns.txt", size=61)),
        ("DestList", destlist([(2, "C:\\Users\\quorvin\\Desktop\\lanterns.txt", "2026-10-19T08:10:02", 1),
                               (1, "C:\\Users\\quorvin\\Documents\\harbour-walk.txt", "2026-10-19T09:02:44", 3)])),
    ])
    (recent / "AutomaticDestinations/9b9cdc69c1c24e2b.automaticDestinations-ms").write_bytes(jl)


if __name__ == "__main__":
    main()
