#!/usr/bin/env python3
"""Post-processing of mkudffs images for structures no Linux tool writes (test data only).

  udf_tools.py meta <img> <rev>      convert a kernel-filled UDF 2.01 hard-disk image (long ADs)
                                     into a UDF 2.50/2.60 layout with a Metadata Partition
  udf_tools.py vat <img> <step>      append one packet-writing step to a mkudffs CD-R (VAT)
                                     image: new data/FEs, rewritten root directory, new VAT
                                     whose "previous VAT ICB" points to the old one

Written from ECMA-167 3rd ed. and OSTA UDF 2.60; the Linux kernel driver (read-only mount)
checks the result in stage_udf.sh.
"""
import struct
import sys
import time

T_OTHER = 1600000000


def crc16(b):
    crc = 0
    for x in b:
        crc ^= x << 8
        for _ in range(8):
            crc = ((crc << 1) ^ 0x1021) if crc & 0x8000 else (crc << 1)
            crc &= 0xFFFF
    return crc


def fix_tag(buf, off, crclen=None):
    if crclen is not None:
        struct.pack_into("<H", buf, off + 10, crclen)
    cl = struct.unpack_from("<H", buf, off + 10)[0]
    struct.pack_into("<H", buf, off + 8, crc16(bytes(buf[off + 16:off + 16 + cl])))
    buf[off + 4] = 0
    buf[off + 4] = sum(buf[off:off + 16]) & 0xFF


def u16(b, o):
    return struct.unpack_from("<H", b, o)[0]


def u32(b, o):
    return struct.unpack_from("<I", b, o)[0]


def u64(b, o):
    return struct.unpack_from("<Q", b, o)[0]


def stamp(t):
    g = time.gmtime(t)
    return struct.pack("<HhBBBBBBBB", 0x1000, g.tm_year, g.tm_mon, g.tm_mday, g.tm_hour,
                       g.tm_min, g.tm_sec, 0, 0, 0)


class Img:
    def __init__(self, path):
        self.path = path
        self.d = bytearray(open(path, "rb").read())
        for ss in (2048, 4096, 512):
            if u16(self.d, 256 * ss) == 2 and u32(self.d, 256 * ss + 12) == 256:
                self.ss = ss
                break
        av = 256 * self.ss
        self.vds = [(u32(self.d, av + 20), u32(self.d, av + 16)), (u32(self.d, av + 28), u32(self.d, av + 24))]
        self.lvds = []
        for loc, ln in self.vds:
            for s in range(loc, loc + ln // self.ss):
                o = s * self.ss
                t = u16(self.d, o)
                if t == 5:
                    self.pstart = u32(self.d, o + 188)
                    self.plen = u32(self.d, o + 192)
                if t == 6:
                    self.lvds.append(o)
                if t == 8:
                    break
        lvd = self.lvds[0]
        self.lbs = u32(self.d, lvd + 212)
        self.fsd = u32(self.d, lvd + 248 + 4)

    def blk(self, lbn):
        return self.pstart * self.ss + lbn * self.lbs

    def save(self):
        open(self.path, "wb").write(self.d)


def fe_info(d, o):
    efe = u16(d, o) == 266
    hdr = 216 if efe else 176
    lea = u32(d, o + (208 if efe else 168))
    lad = u32(d, o + (212 if efe else 172))
    return efe, hdr, lea, lad, u16(d, o + 34) & 7, d[o + 27]


def fids(data):
    out, off = [], 0
    while off + 38 <= len(data) and u16(data, off) == 257:
        l_fi, l_iu = data[off + 19], u16(data, off + 36)
        out.append(off)
        off += (38 + l_iu + l_fi + 3) & ~3
    return out


# --- Metadata Partition -----------------------------------------------------------------------

def cmd_meta(path, rev):
    img = Img(path)
    d, lbs = img.d, img.lbs
    fsd_off = img.blk(img.fsd)
    root = u32(d, fsd_off + 400 + 4)
    # free blocks at the end of the partition: FSD copy, root FE copy, metadata FE, mirror FE
    f_fsd, f_root, f_meta, f_mirror = img.plen - 1, img.plen - 2, img.plen - 3, img.plen - 4
    stack, seen = [root], set()
    while stack:
        lbn = stack.pop()
        if lbn in seen:
            continue
        seen.add(lbn)
        o = img.blk(lbn)
        efe, hdr, lea, lad, adt, ft = fe_info(d, o)
        regions = []
        if adt == 3:
            regions.append((o + hdr + lea, lad))
        else:
            assert adt == 1, "long ADs expected"
            for a in range(o + hdr + lea, o + hdr + lea + lad, 16):
                ln = u32(d, a) & 0x3FFFFFFF
                if ln == 0:
                    break
                regions.append((img.blk(u32(d, a + 4)), ln))
                struct.pack_into("<H", d, a + 8, 1)  # directory data in the metadata partition
        data = bytearray(b"".join(bytes(d[a:a + n]) for a, n in regions))
        for f in fids(data):
            if u16(data, f + 28) == 0:
                struct.pack_into("<H", data, f + 28, 1)
            fix_tag(data, f)
            chars, child = data[f + 18], u32(data, f + 24)
            if chars & 0x0C == 0:
                co = img.blk(child)
                if fe_info(d, co)[5] == 4:
                    stack.append(child)
        pos = 0
        for a, n in regions:
            d[a:a + n] = data[pos:pos + n]
            pos += n
        fix_tag(d, o)
    # FSD and root ICB pointer into the metadata partition
    struct.pack_into("<H", d, fsd_off + 400 + 8, 1)
    struct.pack_into("<H", d, fsd_off + 416 + 24, rev)
    fix_tag(d, fsd_off)
    # move FSD and root FE: the metadata file maps these two blocks elsewhere
    ro = img.blk(root)
    d[img.blk(f_fsd):img.blk(f_fsd) + lbs] = d[fsd_off:fsd_off + lbs]
    d[img.blk(f_root):img.blk(f_root) + lbs] = d[ro:ro + lbs]
    d[fsd_off:fsd_off + lbs] = bytes(lbs)
    d[ro:ro + lbs] = bytes(lbs)
    lo, hi = sorted((img.fsd, root))
    moved = {img.fsd: f_fsd, root: f_root}
    # (first metadata block, physical block, count); everything else maps 1:1
    ext = [(0, 0, lo), (lo, moved[lo], 1), (lo + 1, lo + 1, hi - lo - 1), (hi, moved[hi], 1),
           (hi + 1, hi + 1, img.plen - 4 - hi - 1)]
    ext = [x for x in ext if x[2] > 0]
    # metadata file and mirror (extended file entries with short ADs)
    tmpl = img.blk(f_root)
    for loc, ft in ((f_meta, 250), (f_mirror, 251)):
        o = img.blk(loc)
        e = bytearray(lbs)
        e[0:216] = d[tmpl:tmpl + 216]
        struct.pack_into("<I", e, 12, loc)
        struct.pack_into("<HH", e, 20, 4, 0)  # strategy 4
        struct.pack_into("<H", e, 24, 1)
        e[27] = ft
        struct.pack_into("<IH", e, 28, 0, 0)
        struct.pack_into("<H", e, 34, 0)  # short ADs
        size = (img.plen - 4) * lbs
        struct.pack_into("<QQQ", e, 56, size, size, img.plen - 4)
        struct.pack_into("<Q", e, 200, 0)
        struct.pack_into("<II", e, 208, 0, 8 * len(ext))
        for i, (_, phys, n) in enumerate(ext):
            struct.pack_into("<II", e, 216 + 8 * i, n * lbs, phys)
        e[152:168] = bytes(16)  # no stream directory
        e[136:152] = bytes(16)  # no extended attribute ICB
        fix_tag(e, 0, 216 + 8 * len(ext) - 16)
        d[o:o + lbs] = e
    # logical volume descriptors: second partition map (type 2, Metadata Partition)
    for lo_ in img.lvds:
        assert u32(d, lo_ + 268) == 1
        pm = bytearray(64)
        pm[0], pm[1] = 2, 64
        pm[5:5 + 23] = b"*UDF Metadata Partition"
        struct.pack_into("<H", pm, 4 + 24, rev)
        struct.pack_into("<HH", pm, 36, 1, u16(d, lo_ + 440 + 4))
        struct.pack_into("<IIIIHB", pm, 40, f_meta, f_mirror, 0xFFFFFFFF, 32, 1, 0)
        d[lo_ + 446:lo_ + 446 + 64] = pm
        struct.pack_into("<II", d, lo_ + 264, 70, 2)
        struct.pack_into("<H", d, lo_ + 240, rev)
        struct.pack_into("<H", d, lo_ + 248 + 8, 1)
        fix_tag(d, lo_, 440 + 70 - 16)
    img.save()


# --- VAT (packet writing) ----------------------------------------------------------------------

STEPS = {
    "1": [("add", "a.txt", b"first version of a\n", 1610000000),
          ("add", "b.bin", bytes((i * 7) & 0xFF for i in range(5000)), 1610000100)],
    "2": [("del", "a.txt"),
          ("mod", "b.bin", bytes((i * 11 + 3) & 0xFF for i in range(6000)), 1620000000),
          ("add", "c.txt", b"third file\n", 1620000100)],
}


def cmd_vat(path, step):
    img = Img(path)
    d, lbs = img.d, img.lbs
    last = len(d) // img.ss - 1
    vat_lbn = last - img.pstart
    vo = img.blk(vat_lbn)
    vefe, vhdr, vlea, vlad, vadt, vft = fe_info(d, vo)
    assert vadt == 3, "embedded VAT expected"
    vc = bytes(d[vo + vhdr + vlea:vo + vhdr + vlea + vlad])
    if vft == 248:
        hl = u16(vc, 0)
        header, table = bytearray(vc[:hl]), list(struct.unpack_from("<%dI" % ((len(vc) - hl) // 4), vc, hl))
    else:
        header, table = None, list(struct.unpack_from("<%dI" % ((len(vc) - 36) // 4), vc, 0))
    fsd = img.blk(table[img.fsd])
    root_v = u32(d, fsd + 400 + 4)
    ro = img.blk(table[root_v])
    efe, hdr, lea, lad, adt, ft = fe_info(d, ro)
    assert adt == 3
    rdata = bytes(d[ro + hdr + lea:ro + hdr + lea + lad])
    entries = []  # (name, chars, icb lbn, uid)
    for f in fids(rdata):
        l_fi, l_iu = rdata[f + 19], u16(rdata, f + 36)
        name = rdata[f + 38 + l_iu:f + 38 + l_iu + l_fi]
        entries.append([name, rdata[f + 18], u32(rdata, f + 24), u32(rdata, f + 32)])
    nxt = vat_lbn + 1
    out = bytearray()

    def alloc(buf):
        nonlocal nxt
        lbn = nxt
        n = max(1, (len(buf) + lbs - 1) // lbs)
        out.extend(buf + bytes(n * lbs - len(buf)))
        nxt += n
        return lbn

    uid = 100 + len(table) * 10
    tmpl = bytes(d[ro:ro + hdr])
    for op in STEPS[step]:
        kind, name = op[0], b"\x08" + op[1].encode()
        if kind == "del":
            entries = [e for e in entries if e[0] != name]
            continue
        data, mtime = op[2], op[3]
        data_lbn = alloc(data)
        e = bytearray(tmpl)
        e[27] = 5
        struct.pack_into("<H", e, 34, 1)  # long ADs into the physical partition
        struct.pack_into("<H", e, 48, 1)
        struct.pack_into("<Q", e, 56, len(data))
        nblk = (len(data) + lbs - 1) // lbs
        if efe:
            struct.pack_into("<QQ", e, 64, len(data), nblk)
            for o in (80, 92, 104, 116):
                e[o:o + 12] = stamp(mtime)
            struct.pack_into("<Q", e, 200, uid)
            struct.pack_into("<II", e, 208, 0, 16)
        else:
            struct.pack_into("<Q", e, 64, nblk)
            for o in (72, 84, 96):
                e[o:o + 12] = stamp(mtime)
            struct.pack_into("<Q", e, 160, uid)
            struct.pack_into("<II", e, 168, 0, 16)
        e += struct.pack("<IIH6x", len(data), data_lbn, 0)
        if kind == "add":
            v = len(table)
            table.append(0)
            entries.append([name, 0, v, uid])
        else:
            ent = next(x for x in entries if x[0] == name)
            v = ent[2]
            ent[3] = uid
            struct.pack_into("<Q", e, 200 if efe else 160, uid)
        struct.pack_into("<I", e, 12, v)  # FE lives in the virtual partition
        fix_tag(e, 0, len(e) - 16)
        table[v] = alloc(bytes(e))
        uid += 1
    # rewritten root directory (FIDs embedded in the FE)
    fb = bytearray()
    for name, chars, lbn, u in entries:
        f = bytearray(38)
        struct.pack_into("<HHBBHHHI", f, 0, 257, u16(d, ro + 2), 0, 0, 0, 0, 0, root_v)
        struct.pack_into("<HBB", f, 16, 1, chars, len(name))
        struct.pack_into("<IIH", f, 20, lbs, lbn, 1)
        struct.pack_into("<I", f, 32, u)
        f += name
        f += bytes((-len(f)) % 4)
        fix_tag(f, 0, len(f) - 16)
        fb += f
    r = bytearray(tmpl)
    struct.pack_into("<Q", r, 56, len(fb))
    if efe:
        struct.pack_into("<Q", r, 64, len(fb))
    struct.pack_into("<II", r, 208 if efe else 168, 0, len(fb))
    r += fb
    fix_tag(r, 0, len(r) - 16)
    table[root_v] = alloc(bytes(r))
    # new VAT ICB, last block of the track
    if header is not None:
        struct.pack_into("<I", header, 132, vat_lbn)
        vc = bytes(header) + struct.pack("<%dI" % len(table), *table)
    else:
        vc = struct.pack("<%dI" % len(table), *table) + vc[-36:-4] + struct.pack("<I", vat_lbn)
    v = bytearray(d[vo:vo + vhdr + vlea])
    struct.pack_into("<I", v, 12, nxt)
    struct.pack_into("<Q", v, 56, len(vc))
    if vefe:
        struct.pack_into("<Q", v, 64, len(vc))
    struct.pack_into("<I", v, 212 if vefe else 172, len(vc))
    v += vc
    assert len(v) <= lbs
    fix_tag(v, 0, len(v) - 16)
    alloc(bytes(v))
    d += out
    img.save()


if __name__ == "__main__":
    if sys.argv[1] == "meta":
        cmd_meta(sys.argv[2], int(sys.argv[3], 16))
    elif sys.argv[1] == "vat":
        cmd_vat(sys.argv[2], sys.argv[3])
