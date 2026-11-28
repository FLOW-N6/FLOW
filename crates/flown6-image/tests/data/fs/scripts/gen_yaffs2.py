#!/usr/bin/env python3
"""Synthetic YAFFS2 NAND dumps for the YAFFS2 reader tests (no Debian package ships
mkyaffs2image; the official tool also writes only one sequence number and no history).

Written from the public format description ("How YAFFS works", the yaffs_packedtags2.h and
yaffs_guts.h layouts): a log-structured writer that appends chunks to blocks, every block gets
the next sequence number, object headers carry the "extra header info" in the tags.

Usage: gen_yaffs2.py <tree> <out.img> oob|inband

  oob     2048-byte chunks + 64-byte spare (dump with OOB), packed tags 2 incl. ECC part at
          spare offset 2 (behind the bad block marker), 64 chunks per block. Contains the
          standard tree plus history: versions.txt (rewritten), trunc.bin (shrunk),
          gone/deleted.txt (unlinked -> deleted), dir1/hard.txt (hard link to hello.txt).
  inband  4096-byte chunks without OOB, tags in-band in the last 16 bytes of each chunk,
          32 chunks per block; hello.txt, dir1/dir2/nested.txt, big.bin, versions.txt.
"""
import os
import stat
import struct
import sys

FILE, SYMLINK, DIR, HARDLINK, SPECIAL = 1, 2, 3, 4, 5
ROOT, LOSTFOUND, UNLINKED, DELETED = 1, 2, 3, 4
T = 1600000000


class Writer:
    def __init__(self, chunk, spare, per_block, inband, tag_off):
        self.chunk, self.spare, self.per_block = chunk, spare, per_block
        self.inband, self.tag_off = inband, tag_off
        self.data_size = chunk - 16 if inband else chunk
        self.out = bytearray()
        self.seq = 0x1000 - 1
        self.used = per_block  # force a new block on the first chunk
        self.next_id = 0x100
        self.dirs = {}

    def new_block(self):
        self.seq += 1
        self.used = 0

    def put(self, obj_id, chunk_id, n_bytes, data):
        if self.used == self.per_block:
            self.new_block()
        data = bytes(data) + b"\xff" * (self.data_size - len(data))
        tags = struct.pack("<IIII", self.seq, obj_id, chunk_id, n_bytes)
        if self.inband:
            self.out += data + tags
        else:
            spare = bytearray(b"\xff" * self.spare)
            # tags part + ECC part (col_parity u8, pad, line_parity u32, line_parity_prime u32);
            # the ECC is not checked by the reader, zeros stand for a computed value
            spare[self.tag_off:self.tag_off + 28] = tags + bytes(12)
            self.out += data + spare
        self.used += 1

    def header(self, obj_id, ty, parent, name, size=0, mtime=T, mode=0o100644, alias=b"",
               equiv=0, shrink=False):
        if ty == DIR and parent == ROOT:
            self.dirs.setdefault(name, obj_id)
        h = bytearray(b"\xff" * 512)
        struct.pack_into("<IIH", h, 0, ty, parent, 0xFFFF)
        nm = name.encode()[:255]
        h[10:266] = nm + bytes(256 - len(nm))
        struct.pack_into("<IIIIIIIi", h, 268, mode, 0, 0, mtime, mtime, mtime,
                         size & 0xFFFFFFFF, equiv)
        h[300:460] = alias + bytes(160 - len(alias))
        struct.pack_into("<I", h, 460, 0)
        struct.pack_into("<IIII", h, 488, 0, 0, size >> 32, 0)
        struct.pack_into("<iI", h, 504, 0, 1 if shrink else 0)
        tag_chunk = 0x80000000 | parent | (0x40000000 if shrink else 0)
        tag_obj = obj_id | (ty << 28)
        n = equiv if ty == HARDLINK else (size & 0xFFFFFFFF if ty == FILE else 0)
        self.put(tag_obj, tag_chunk, n, h)

    def data(self, obj_id, content, skip_zero=True):
        ds = self.data_size
        for i in range(0, len(content), ds):
            piece = content[i:i + ds]
            if skip_zero and not any(piece):
                continue  # hole
            self.put(obj_id, i // ds + 1, len(piece), piece)

    def alloc(self):
        self.next_id += 1
        return self.next_id

    def pad(self, total):
        """Fill to `total` bytes with erased flash."""
        unit = self.chunk + (0 if self.inband else self.spare)
        while len(self.out) < total:
            self.out += b"\xff" * unit


def add_tree(w, src, parent, only=None):
    for name in sorted(os.listdir(src)):
        p = os.path.join(src, name)
        rel = os.path.relpath(p, sys.argv[1])
        st = os.lstat(p)
        if only is not None and not any(o == rel or o.startswith(rel + "/") for o in only):
            continue
        oid = w.alloc()
        if stat.S_ISLNK(st.st_mode):
            w.header(oid, SYMLINK, parent, name, mtime=int(st.st_mtime), mode=0o120777,
                     alias=os.readlink(p).encode())
        elif stat.S_ISDIR(st.st_mode):
            w.header(oid, DIR, parent, name, mtime=int(st.st_mtime), mode=0o40755)
            add_tree(w, p, oid, only)
        else:
            content = open(p, "rb").read()
            # header first (size 0), data, then the final header with the size
            w.header(oid, FILE, parent, name, 0, mtime=int(st.st_mtime))
            w.data(oid, content)
            w.header(oid, FILE, parent, name, len(content), mtime=int(st.st_mtime))
            if rel == "hello.txt":
                w.hello = (oid, parent)


def main():
    tree, out, mode = sys.argv[1], sys.argv[2], sys.argv[3]
    if mode == "oob":
        w = Writer(2048, 64, 64, False, 2)
        add_tree(w, tree, ROOT)
        # rewritten file: old version stays on flash with an earlier sequence number
        v = w.alloc()
        w.header(v, FILE, ROOT, "versions.txt", 0)
        old = b"version one\n" * 400
        w.data(v, old)
        w.header(v, FILE, ROOT, "versions.txt", len(old))
        w.new_block()
        new = b"version two!\n" * 300
        w.header(v, FILE, ROOT, "versions.txt", 0, shrink=True)
        w.data(v, new)
        w.header(v, FILE, ROOT, "versions.txt", len(new), mtime=T + 60)
        # shrunk file
        t = w.alloc()
        full = bytes((i * 7) & 0xFF for i in range(5000))
        w.header(t, FILE, ROOT, "trunc.bin", 0)
        w.data(t, full)
        w.header(t, FILE, ROOT, "trunc.bin", len(full))
        w.new_block()
        w.header(t, FILE, ROOT, "trunc.bin", 100, mtime=T + 120, shrink=True)
        # hard link
        hello, _ = w.hello
        h = w.alloc()
        w.header(h, HARDLINK, w.dirs["dir1"], "hard.txt", mode=0o100644, equiv=hello)
        # deleted file: gone/deleted.txt is written, then unlinked and moved to "deleted"
        g = w.alloc()
        w.header(g, DIR, ROOT, "gone", mode=0o40755)
        d = w.alloc()
        gone_data = b"deleted yaffs2 file\n" * 150
        w.header(d, FILE, g, "deleted.txt", 0)
        w.data(d, gone_data)
        w.header(d, FILE, g, "deleted.txt", len(gone_data))
        w.new_block()
        w.header(d, FILE, UNLINKED, "unlinked", len(gone_data))
        w.header(d, FILE, DELETED, "deleted", len(gone_data))
        w.pad(4 << 20)
    elif mode == "inband":
        w = Writer(4096, 0, 32, True, 0)
        add_tree(w, tree, ROOT, only=["hello.txt", "dir1/dir2/nested.txt", "big.bin"])
        v = w.alloc()
        w.header(v, FILE, ROOT, "versions.txt", 0)
        w.data(v, b"version one\n" * 400)
        w.header(v, FILE, ROOT, "versions.txt", 4800)
        w.new_block()
        new = b"version two!\n" * 300
        w.header(v, FILE, ROOT, "versions.txt", 0, shrink=True)
        w.data(v, new)
        w.header(v, FILE, ROOT, "versions.txt", len(new), mtime=T + 60)
        w.pad(1 << 20)
    else:
        sys.exit("mode: oob|inband")
    open(out, "wb").write(w.out)


if __name__ == "__main__":
    main()
