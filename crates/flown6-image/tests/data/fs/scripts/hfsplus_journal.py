#!/usr/bin/env python3
"""Writes an HFS+ journal from saved states of a volume (the Linux driver keeps none).

  hfsplus_journal.py <image> <state0> <state1> ...

One transaction per step state[i-1] -> state[i]: every metadata block that changed (volume
header sectors, allocation file blocks, nodes of the catalog, extents overflow and attributes
trees), with the content of state[i]. <image> must hold the last state; its journal buffer is
overwritten. The journal is clean (start == end): the transactions are history, as on a
cleanly unmounted volume. The first transaction starts 6 KiB before the end of the buffer and
wraps around. Leaf nodes go into the journal with a zeroed free area: the copies carry the
records valid at that time, not what the Linux driver leaves behind in the slack.

Layout after Apple TN1150 ("Journal": journal_header, block_list_header, block_info and the
checksum routine), little endian as written by Intel and ARM Macs. Not checked against a
journal written by macOS.
"""
import struct
import sys

SECTOR = 512
BLHDR_SIZE = 4096
MAGIC, ENDIAN = 0x4A4E4C78, 0x12345678


def checksum(b):
    c = 0
    for x in b:
        c = ((c << 8) & 0xFFFFFFFF) ^ ((c + x) & 0xFFFFFFFF)
    return ~c & 0xFFFFFFFF


class Volume:
    def __init__(self, img):
        self.img = img
        vh = img[1024:1536]
        assert vh[:2] in (b"H+", b"HX")
        self.bs = struct.unpack(">I", vh[40:44])[0]
        self.total = struct.unpack(">I", vh[44:48])[0]
        self.jib = struct.unpack(">I", vh[12:16])[0]
        self.forks = {n: self.fork(vh, o) for n, o in
                      (("alloc", 112), ("extents", 192), ("catalog", 272), ("attributes", 352))}

    def fork(self, vh, o):
        ext = [struct.unpack(">II", vh[o + 16 + i * 8:o + 24 + i * 8]) for i in range(8)]
        return [e for e in ext if e[1]]

    def units(self):
        """(byte offset, length, is_tree) of every metadata unit."""
        out = [(1024, SECTOR, False), (self.total * self.bs - 1024, SECTOR, False)]
        for name, ext in self.forks.items():
            unit = self.bs
            if name != "alloc" and ext:
                first = ext[0][0] * self.bs
                unit = struct.unpack(">H", self.img[first + 32:first + 34])[0]
            assert all((c * self.bs) % unit == 0 for _, c in ext)
            for s, c in ext:
                for off in range(s * self.bs, (s + c) * self.bs, unit):
                    out.append((off, unit, name != "alloc"))
        return out


def clean(node):
    """Leaf node with its free area zeroed."""
    n = len(node)
    kind, height, nrec = struct.unpack(">bBH", node[8:12])
    if kind != -1 or 14 + 2 * (nrec + 1) > n:
        return node
    table = n - 2 * (nrec + 1)
    free = struct.unpack(">H", node[table:table + 2])[0]
    if not 14 <= free <= table:
        return node
    return node[:free] + b"\0" * (table - free) + node[table:]


def unit_data(img, off, length, tree):
    d = img[off:off + length]
    return clean(d) if tree else d


def build(args):
    path, states = args[0], [open(p, "rb").read() for p in args[1:]]
    img = bytearray(open(path, "rb").read())
    vol = Volume(states[-1])
    # the tree files as they lie in the last state (the attributes file appears with the
    # first extended attribute; before that its blocks are unused)
    units = vol.units()
    jib = vol.jib * vol.bs
    flags = struct.unpack(">I", img[jib:jib + 4])[0]
    joff, jsize = struct.unpack(">QQ", img[jib + 36:jib + 52])
    assert flags & 1 and jsize % SECTOR == 0
    # transactions: block list header plus the block copies
    txs = []
    for i in range(1, len(states)):
        blocks = [(off, unit_data(states[i], off, n, tree)) for off, n, tree in units
                  if states[i][off:off + n] != states[i - 1][off:off + n]]
        assert 0 < len(blocks) < BLHDR_SIZE // 16 - 1
        infos = b"".join(struct.pack("<QII", off // SECTOR, len(d), checksum(d)) for off, d in blocks)
        data = b"".join(d for _, d in blocks)
        # max_blocks, num_blocks, bytes_used, checksum, flags (check checksums | first header),
        # binfo[0]: next pointer (unused on disk), size, sequence number
        head = struct.pack("<HHIIIQII", BLHDR_SIZE // 16 - 1, len(blocks) + 1,
                           BLHDR_SIZE + len(data), 0, 3, 0, 0, i)
        head = head[:8] + struct.pack("<I", checksum(head)) + head[12:]
        txs.append((head + infos).ljust(BLHDR_SIZE, b"\0") + data)
        print("transaction %d: %d blocks, %d bytes" % (i, len(blocks), len(txs[-1])))
    # the ring: the first transaction starts 6 KiB before the end of the buffer
    pos = jsize - 6144
    ring = bytearray(jsize)
    for t in txs:
        for k in range(0, len(t), SECTOR):
            ring[pos:pos + SECTOR] = t[k:k + SECTOR]
            pos += SECTOR
            if pos == jsize:
                pos = SECTOR
    start = end = pos
    head = struct.pack("<IIQQQIII", MAGIC, ENDIAN, start, end, jsize, BLHDR_SIZE, 0, SECTOR)
    head = head[:36] + struct.pack("<I", checksum(head)) + head[40:] + struct.pack("<I", len(txs) + 1)
    ring[:len(head)] = head
    img[joff:joff + jsize] = ring
    # journal info block: in the file system, initialised
    img[jib:jib + 4] = struct.pack(">I", 1)
    # last mounted by a journaling implementation
    for vh in (1024, vol.total * vol.bs - 1024):
        img[vh + 8:vh + 12] = b"HFSJ"
    open(path, "wb").write(img)
    print("journal at %d, %d bytes, start %d end %d" % (joff, jsize, start, end))


if __name__ == "__main__":
    build(sys.argv[1:])
