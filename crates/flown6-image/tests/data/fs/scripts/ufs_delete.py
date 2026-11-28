#!/usr/bin/env python3
"""Simulates the on-disk state of deleted files in a UFS1/UFS2 image written by makefs.

Usage: ufs_delete.py <image> [--btime <name> <unix-time>] <dir> <name> [--wipe-name] ...

--btime sets di_birthtime of the file <name> in the root directory (UFS2 only; makefs on
Linux has no birth time to copy and writes 0).

For each <dir> <name> pair (path relative to the root, one directory level below the root):
  * the directory entry is removed the way FFS does it: the d_reclen of the preceding entry
    in the same 512-byte directory block is extended over it (the old entry stays in the
    slack behind it); with --wipe-name the old entry is zeroed as well (name lost),
  * the inode's bit in the cylinder group inode bitmap is cleared, di_nlink is set to 0 and
    the cg/superblock free inode counts are adjusted,
  * the file's fragments are marked free in the cylinder group free fragment bitmap.
Block pointers, size and times in the inode stay intact (no truncation).
"""
import struct
import sys

UFS1, UFS2 = 0x011954, 0x19540119


class Fs:
    def __init__(self, img):
        self.d = img
        for loc in (8192, 65536, 0, 262144):
            for e in "<>":
                m = struct.unpack_from(e + "I", img, loc + 1372)[0]
                if m in (UFS1, UFS2):
                    self.e, self.sbo, self.ufs2 = e, loc, m == UFS2
                    break
            else:
                continue
            break
        else:
            sys.exit("no UFS superblock")
        g = lambda o: struct.unpack_from(self.e + "i", img, self.sbo + o)[0]
        self.cblkno, self.iblkno = g(12), g(16)
        self.ncg, self.bsize, self.fsize, self.frag = g(44), g(48), g(52), g(56)
        self.ipg, self.fpg = g(184), g(188)
        self.cgoffset, self.cgmask = g(24), g(28)
        self.isize = 256 if self.ufs2 else 128

    def u(self, fmt, off):
        return struct.unpack_from(self.e + fmt, self.d, off)[0]

    def p(self, fmt, off, v):
        struct.pack_into(self.e + fmt, self.d, off, v)

    def cgstart(self, c):
        base = c * self.fpg
        if self.ufs2:
            return base
        return base + self.cgoffset * (c & ~self.cgmask)

    def inode_off(self, n):
        c, i = divmod(n, self.ipg)
        return (self.cgstart(c) + self.iblkno) * self.fsize + i * self.isize

    def cg_off(self, c):
        return (self.cgstart(c) + self.cblkno) * self.fsize

    def inode(self, n):
        o = self.inode_off(n)
        if self.ufs2:
            size = self.u("Q", o + 16)
            db = [self.u("q", o + 112 + 8 * k) for k in range(12)]
        else:
            size = self.u("Q", o + 8)
            db = [self.u("i", o + 40 + 4 * k) for k in range(12)]
        return size, db

    def dir_blocks(self, n):
        size, db = self.inode(n)
        nb = -(-size // self.bsize)
        assert nb <= 12, "directory too large for this helper"
        for k in range(nb):
            yield db[k] * self.fsize, min(self.bsize, size - k * self.bsize)

    def lookup(self, dino, name):
        for off, ln in self.dir_blocks(dino):
            for chunk in range(off, off + ln, 512):
                prev, pos = None, chunk
                while pos < chunk + 512:
                    ino, reclen = self.u("I", pos), self.u("H", pos + 4)
                    nl = self.d[pos + 7]  # 4.4BSD format (d_type, d_namlen)
                    if ino and self.d[pos + 8:pos + 8 + nl] == name:
                        return ino, pos, prev
                    prev, pos = pos, pos + reclen
        sys.exit(f"{name!r} not found")

    def delete(self, dname, fname, wipe):
        dino, _, _ = self.lookup(2, dname.encode())
        ino, pos, prev = self.lookup(dino, fname.encode())
        reclen = self.u("H", pos + 4)
        if prev is None:
            self.p("I", pos, 0)
        else:
            self.p("H", prev + 4, self.u("H", prev + 4) + reclen)
        if wipe:  # only the entry itself, later slack may hold other old entries
            need = (8 + self.d[pos + 7] + 1 + 3) & ~3
            self.d[pos:pos + need] = bytes(need)
        # inode: nlink 0, bit in the cg inode bitmap
        io = self.inode_off(ino)
        self.p("H", io + 2, 0)
        c, i = divmod(ino, self.ipg)
        cg = self.cg_off(c)
        iused = self.u("I", cg + 92)
        self.d[cg + iused + i // 8] &= ~(1 << (i % 8)) & 0xFF
        self.p("i", cg + 24 + 8, self.u("i", cg + 24 + 8) + 1)  # cg_cs.cs_nifree
        # fragments: mark free
        size, db = self.inode(ino)
        nb = -(-size // self.bsize)
        assert nb <= 12, "file too large for this helper"
        for k in range(nb):
            nfr = -(-min(self.bsize, size - k * self.bsize) // self.fsize)
            for f in range(db[k], db[k] + nfr):
                fc, rel = divmod(f, self.fpg)
                cgo = self.cg_off(fc)
                freeoff = self.u("I", cgo + 96)
                self.d[cgo + freeoff + rel // 8] |= 1 << (rel % 8)
        print(f"deleted {dname}/{fname}: inode {ino}, wipe={wipe}")


def main():
    path, args = sys.argv[1], sys.argv[2:]
    with open(path, "rb") as f:
        fs = Fs(bytearray(f.read()))
    while args and args[0] == "--btime":
        ino, _, _ = fs.lookup(2, args[1].encode())
        fs.p("q", fs.inode_off(ino) + 56, int(args[2]))
        args = args[3:]
    while args:
        dname, fname, args = args[0], args[1], args[2:]
        wipe = bool(args) and args[0] == "--wipe-name"
        if wipe:
            args = args[1:]
        fs.delete(dname, fname, wipe)
    with open(path, "wb") as f:
        f.write(fs.d)


if __name__ == "__main__":
    main()
