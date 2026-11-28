#!/usr/bin/env python3
"""Pads the names "." and ".." of the root directory item that mkreiserfs --format 3.5 writes
(35 bytes) to 8 bytes each (48 bytes, as the kernel itself writes empty 3.5 directories).
Linux 6.1 rejects directory items shorter than entry_count * 24 bytes and would not mount
the fresh 3.5 file system otherwise. Usage: reiserfs35_pad.py <image>
"""
import struct
import sys

p = sys.argv[1]
with open(p, "r+b") as f:
    f.seek(65536)
    sb = f.read(204)
    assert sb[52:58] == b"ReIsEr" and struct.unpack_from("<H", sb, 72)[0] == 0, "no 3.5 file system"
    root = struct.unpack_from("<I", sb, 8)[0]
    bs = struct.unpack_from("<H", sb, 44)[0]
    f.seek(root * bs)
    blk = bytearray(f.read(bs))
    level, nr = struct.unpack_from("<HH", blk, 0)
    assert level == 1, "root is not a leaf"
    items = []
    for i in range(nr):
        ih = blk[24 + 24 * i: 48 + 24 * i]
        ln, loc = struct.unpack_from("<HH", ih, 18)
        items.append([bytearray(ih), bytes(blk[loc:loc + ln])])
    for ih, body in items:
        dirid, objid, off, uniq = struct.unpack_from("<IIII", ih, 0)
        count = struct.unpack_from("<H", ih, 16)[0]
        if (dirid, objid, uniq) != (1, 2, 500):
            continue
        heads, names, end = [], [], len(body)
        for j in range(count):
            h = bytearray(body[16 * j: 16 * j + 16])
            loc = struct.unpack_from("<H", h, 12)[0]
            names.append(body[loc:end].rstrip(b"\0"))
            end = loc
            heads.append(h)
        pos = 16 * count + sum((len(n) + 7) // 8 * 8 for n in names)
        new = bytearray(pos)
        for j, (h, n) in enumerate(zip(heads, names)):
            pos -= (len(n) + 7) // 8 * 8
            struct.pack_into("<H", h, 12, pos)
            new[16 * j: 16 * j + 16] = h
            new[pos:pos + len(n)] = n
        body_index = [x[0] for x in items].index(ih)
        items[body_index][1] = bytes(new)
    end = bs
    for i, (ih, body) in enumerate(items):
        end -= len(body)
        struct.pack_into("<HH", ih, 18, len(body), end)
        blk[24 + 24 * i: 48 + 24 * i] = ih
        blk[end:end + len(body)] = body
    struct.pack_into("<H", blk, 4, end - 24 - 24 * nr)
    f.seek(root * bs)
    f.write(blk)
