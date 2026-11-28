#!/usr/bin/env python3
"""Extra files for single file systems.

  extras.py far <dir>   far.bin: 9 GiB + 4 KiB sparse file with four 4 KiB data blocks
                        (ext2 triple-indirect, F2FS double-indirect node blocks)
  extras.py frag <dir>  frag/a.bin and frag/b.bin, 1 MiB each, written interleaved in
                        4 KiB pieces with fsync so that both are heavily fragmented
                        (HFS+ extents overflow tree)
  extras.py decmpfs <dir> apfs|hfs
                        cmp/inline.txt (decmpfs type 3, zlib in the xattr), cmp/rsrc.bin
                        (APFS only; type 4, zlib blocks in the resource fork; last block stored raw),
                        cmp/lzfse.bin (type 11, damaged stream). The data forks stay empty.
                        Linux cannot set UF_COMPRESSED; the tests set it by patching the
                        inode (APFS) or catalog record (HFS+).
"""
import os
import struct
import sys
import zlib

T = 1600000000
FAR = [(0, 0x11), (5 << 20, 0x22), (13 << 20, 0x33), (9 << 30, 0x44)]


def far(d):
    p = os.path.join(d, "far.bin")
    with open(p, "wb") as f:
        for off, val in FAR:
            f.seek(off)
            f.write(bytes([val]) * 4096)
    os.utime(p, (T, T))


def frag(d):
    os.makedirs(os.path.join(d, "frag"), exist_ok=True)
    pa, pb = os.path.join(d, "frag/a.bin"), os.path.join(d, "frag/b.bin")
    with open(pa, "wb") as a, open(pb, "wb") as b:
        for i in range(256):
            a.write(bytes([(i * 7 + k) & 0xFF for k in range(4096)]))
            a.flush()
            os.fsync(a.fileno())
            b.write(bytes([(i * 13 + k * 3) & 0xFF for k in range(4096)]))
            b.flush()
            os.fsync(b.fileno())
    for p in (pa, pb, os.path.join(d, "frag")):
        os.utime(p, (T, T))


INLINE = b"compressed inline data\n" * 20
RSRC = bytes(((i * 7) + (i // 300)) & 0xFF for i in range(150000))


def decmpfs_header(ty, size):
    return struct.pack("<4sIQ", b"fpmc", ty, size)


def resource_fork(data):
    blocks = []
    for k, off in enumerate(range(0, len(data), 65536)):
        chunk = data[off:off + 65536]
        blocks.append(b"\xff" + chunk if off + 65536 >= len(data) else zlib.compress(chunk))
    table_len = 4 + 8 * len(blocks)
    table = struct.pack("<I", len(blocks))
    pos = table_len
    for b in blocks:
        table += struct.pack("<II", pos, len(b))
        pos += len(b)
    body = table + b"".join(blocks)
    header = struct.pack(">IIII", 256, 256 + 4 + len(body), len(body) + 4, 50)
    header += b"\0" * (256 - len(header))
    # resource map (minimal, 50 bytes) after the data, as written by macOS
    return header + struct.pack(">I", len(body)) + body + b"\0" * 50


def decmpfs(d, mode):
    base = os.path.join(d, "cmp")
    os.makedirs(base, exist_ok=True)
    files = {
        "inline.txt": (decmpfs_header(3, len(INLINE)) + zlib.compress(INLINE), None),
        "rsrc.bin": (decmpfs_header(4, len(RSRC)), resource_fork(RSRC)),
        "lzfse.bin": (decmpfs_header(11, 10) + b"bvx2junk", None),
    }
    if mode != "apfs":
        # Linux can no longer write resource forks (<file>/rsrc returns ENOTDIR)
        del files["rsrc.bin"]
    for name, (xattr, rsrc) in files.items():
        p = os.path.join(base, name)
        open(p, "wb").close()
        os.setxattr(p, "osx.com.apple.decmpfs", xattr)
        if rsrc is not None:
            os.setxattr(p, "osx.com.apple.ResourceFork", rsrc)
        os.utime(p, (T, T))
    os.utime(base, (T, T))


if __name__ == "__main__":
    {"far": far, "frag": frag, "decmpfs": decmpfs}[sys.argv[1]](*sys.argv[2:])
