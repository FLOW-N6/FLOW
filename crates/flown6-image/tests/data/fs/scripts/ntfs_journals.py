#!/usr/bin/env python3
"""Helpers for stage_ntfs_journals.sh (ADR 0028): reads the MFT of an NTFS image and writes
SIMULATED journals into it, because no Linux driver writes $UsnJrnl or a $LogFile.

  dump <image> <json>     used MFT entries (path -> number, sequence, parent, raw data)
  check <image> <json>    checks that the deleted files had reallocated entries
  usn <image> <json>      fill $Extend/$UsnJrnl:$J with USN_RECORD_V2/V3/V4
  logfile <image> <json>  fill $LogFile with restart pages and RCRD pages

The structures follow the public format descriptions (USN_RECORD_V2/V3/V4,
Log File Service); the references come from the real image before the deletion.
"""
import json
import struct
import sys

SECTOR = 512
T0 = 1600000000


def filetime(unix):
    return (unix + 11644473600) * 10000000


class Ntfs:
    def __init__(self, path):
        self.f = open(path, "r+b")
        boot = self.read(0, 512)
        assert boot[3:11] == b"NTFS    "
        bps, spc = struct.unpack_from("<HB", boot, 0x0B)
        self.cluster = bps * spc
        raw = struct.unpack_from("<b", boot, 0x40)[0]
        self.rec_size = 1 << -raw if raw < 0 else raw * self.cluster
        self.mft_off = struct.unpack_from("<Q", boot, 0x30)[0] * self.cluster
        rec0 = self.fix(self.read(self.mft_off, self.rec_size))
        data = [a for a in self.attrs(rec0) if a["type"] == 0x80 and a["name"] == ""][0]
        self.mft_runs = data["runs"]
        self.total = data["size"] // self.rec_size

    def read(self, off, n):
        self.f.seek(off)
        return self.f.read(n)

    def write(self, off, data):
        self.f.seek(off)
        self.f.write(data)

    @staticmethod
    def fix(rec):
        """Apply fixups: the entry as it looks in memory."""
        rec = bytearray(rec)
        ofs, cnt = struct.unpack_from("<HH", rec, 4)
        for i in range(1, cnt):
            rec[i * SECTOR - 2:i * SECTOR] = rec[ofs + 2 * i:ofs + 2 * i + 2]
        return rec

    def logical(self, runs, off):
        """File offset -> image offset via a run list [(vcn, len, lcn|None)]."""
        for vcn, n, lcn in runs:
            if vcn * self.cluster <= off < (vcn + n) * self.cluster:
                assert lcn is not None
                return lcn * self.cluster + off - vcn * self.cluster
        raise ValueError(off)

    def record(self, n):
        raw = self.read(self.logical(self.mft_runs, n * self.rec_size), self.rec_size)
        return self.fix(raw) if raw[:4] == b"FILE" else None

    @staticmethod
    def runs(b):
        out, p, lcn, vcn = [], 0, 0, 0
        while p < len(b) and b[p]:
            ls, os_ = b[p] & 15, b[p] >> 4
            n = int.from_bytes(b[p + 1:p + 1 + ls], "little")
            if os_:
                lcn += int.from_bytes(b[p + 1 + ls:p + 1 + ls + os_], "little", signed=True)
                out.append((vcn, n, lcn))
            else:
                out.append((vcn, n, None))
            vcn += n
            p += 1 + ls + os_
        return out

    def attrs(self, rec):
        p = struct.unpack_from("<H", rec, 0x14)[0]
        while p + 16 <= len(rec):
            ty, ln = struct.unpack_from("<II", rec, p)
            if ty == 0xFFFFFFFF or ln < 16:
                break
            a = rec[p:p + ln]
            nlen, noff = a[9], struct.unpack_from("<H", a, 10)[0]
            at = {"type": ty, "name": a[noff:noff + 2 * nlen].decode("utf-16-le")}
            if a[8] == 0:
                vlen, voff = struct.unpack_from("<IH", a, 0x10)
                at["value"] = bytes(a[voff:voff + vlen])
            else:
                at["runs"] = self.runs(a[struct.unpack_from("<H", a, 0x20)[0]:])
                at["size"] = struct.unpack_from("<Q", a, 0x30)[0]
            yield at
            p += ln

    def files(self):
        """Used base entries: number -> details."""
        out = {}
        for n in range(self.total):
            rec = self.record(n)
            if rec is None:
                continue
            seq, _, _, flags = struct.unpack_from("<HHHH", rec, 0x10)
            if not flags & 1 or struct.unpack_from("<Q", rec, 0x20)[0] & 0xFFFFFFFFFFFF:
                continue
            names = []
            attrs = list(self.attrs(rec))
            for a in attrs:
                if a["type"] == 0x30:
                    v = a["value"]
                    names.append((v[0x41] == 2, struct.unpack_from("<Q", v, 0)[0],
                                  v[0x42:0x42 + 2 * v[0x40]].decode("utf-16-le"), v))
            if not names:
                continue
            names.sort(key=lambda x: x[0])
            _, parent, name, fn = names[0]
            used = struct.unpack_from("<I", rec, 0x18)[0]
            out[n] = {"rec": n, "seq": seq, "dir": bool(flags & 2), "name": name,
                      "parent": parent & 0xFFFFFFFFFFFF, "parent_seq": parent >> 48,
                      "file_name": fn.hex(), "record": bytes(rec[:used]).hex(), "attrs": attrs}
        return out


def dump(image, out):
    fs = Ntfs(image)
    files = fs.files()

    def path(n, depth=0):
        if n == 5 or depth > 50:
            return ""
        f = files[n]
        p = path(f["parent"], depth + 1)
        return f"{p}/{f['name']}" if p else f["name"]

    res = {}
    for n, f in files.items():
        if n == 5:
            continue
        f = dict(f)
        del f["attrs"]
        res[path(n)] = f
    json.dump(res, open(out, "w"), indent=1, sort_keys=True)


def check(image, js):
    """All references gone since the dump: entry reallocated, except for the two
    most recently deleted files (free)."""
    fs = Ntfs(image)
    before = json.load(open(js))
    live = {(f["rec"], f["seq"]) for f in fs.files().values()}
    reused, free = [], []
    for path, e in before.items():
        if (e["rec"], e["seq"]) in live:
            continue
        in_use = struct.unpack_from("<H", fs.record(e["rec"]), 0x16)[0] & 1
        (reused if in_use else free).append(path)
    print(f"reallocated: {len(reused)}, free: {sorted(free)}")
    assert sorted(free) == ["docs/report-55-quarterly-figures.txt", "late.txt"], free
    assert len(reused) == 44, sorted(reused)


def ref(f):
    return f["rec"] | f["seq"] << 48


def parent_ref(f):
    return f["parent"] | f["parent_seq"] << 48


# ---------------------------------------------------------------- $UsnJrnl:$J

FILE_CREATE, FILE_DELETE, RENAME_OLD, RENAME_NEW, CLOSE, DATA_EXTEND = (
    0x100, 0x200, 0x1000, 0x2000, 0x80000000, 0x2)
A_DIR, A_ARCHIVE = 0x10, 0x20


class Journal:
    """Builds $J: records aligned to 8 bytes, never across a 4096 boundary (rest zeros),
    the USN field is the record's offset in $J."""

    def __init__(self, base):
        self.base = base
        self.buf = bytearray()
        self.t = T0 + 5000

    def _place(self, n):
        pos = len(self.buf)
        if pos % 4096 + n > 4096:
            self.buf += bytes(4096 - pos % 4096)
        return self.base + len(self.buf)

    def v2(self, fref, pref, reason, attrs, name):
        nm = name.encode("utf-16-le")
        n = (0x3C + len(nm) + 7) & ~7
        usn = self._place(n)
        self.t += 1
        r = struct.pack("<IHHQQqqIIIIHH", n, 2, 0, fref, pref, usn, filetime(self.t), reason,
                        0, 0, attrs, len(nm), 0x3C) + nm
        self.buf += r.ljust(n, b"\0")

    def v3(self, fref, pref, reason, attrs, name):
        nm = name.encode("utf-16-le")
        n = (0x4C + len(nm) + 7) & ~7
        usn = self._place(n)
        self.t += 1
        r = struct.pack("<IHHQQQQqqIIIIHH", n, 3, 0, fref, 0, pref, 0, usn, filetime(self.t),
                        reason, 0, 0, attrs, len(nm), 0x4C) + nm
        self.buf += r.ljust(n, b"\0")

    def v4(self, fref, pref):
        n = 0x50
        usn = self._place(n)
        self.buf += struct.pack("<IHHQQQQqIIIHHqq", n, 4, 0, fref, 0, pref, 0, usn, DATA_EXTEND,
                                0, 0, 1, 16, 0, 4096)


def usn(image, js):
    fs = Ntfs(image)
    before = json.load(open(js))
    jr = [f for f in fs.files().values() if f["name"] == "$UsnJrnl"][0]
    data = [a for a in jr["attrs"] if a["type"] == 0x80 and a["name"] == "$J"][0]
    alloc = [r for r in data["runs"] if r[2] is not None]
    assert data["runs"][0][2] is None, "start of $J is not sparse"
    base = alloc[0][0] * fs.cluster
    room = sum(r[1] for r in alloc) * fs.cluster
    j = Journal(base)

    def f(path):
        return before[path]

    def created(path, attrs=A_ARCHIVE):
        e = f(path)
        j.v2(ref(e), parent_ref(e), FILE_CREATE, attrs, e["name"])
        j.v2(ref(e), parent_ref(e), FILE_CREATE | CLOSE, attrs, e["name"])

    def deleted(path, attrs=A_ARCHIVE, rec=j.v2):
        e = f(path)
        rec(ref(e), parent_ref(e), FILE_DELETE | CLOSE, attrs, e["name"])

    # Directories and files are created.
    for d in ("docs", "old", "proj"):
        created(d, A_DIR)
    for p in sorted(before):
        if p.startswith(("docs/", "old/", "proj/ren", "lost/")) or p in ("stay.txt", "late.txt"):
            created(p)
    j.v4(ref(f("docs/keep.txt")), parent_ref(f("docs/keep.txt")))
    # Deleted: report-10 … report-24 (the others are known only to the $I30 slack), one of them as V3.
    for i in range(10, 25):
        deleted(f"docs/report-{i:02}-quarterly-figures.txt", rec=j.v3 if i == 17 else j.v2)
    # The same path deleted a second time (later file in the same MFT entry).
    e = dict(f("docs/report-10-quarterly-figures.txt"))
    e["seq"] += 40
    j.v2(ref(e), parent_ref(e), FILE_DELETE | CLOSE, A_ARCHIVE, e["name"])
    # Directory old deleted with its contents; its name remains only in the journal.
    deleted("old/a.txt")
    deleted("old/b.txt")
    deleted("old", A_DIR)
    # Renamed, then deleted: the last name counts.
    e = f("proj/renamed-before.txt")
    j.v2(ref(e), parent_ref(e), RENAME_OLD, A_ARCHIVE, "renamed-before.txt")
    j.v2(ref(e), parent_ref(e), RENAME_NEW, A_ARCHIVE, "after.txt")
    j.v2(ref(e), parent_ref(e), RENAME_NEW | CLOSE, A_ARCHIVE, "after.txt")
    j.v2(ref(e), parent_ref(e), FILE_DELETE | CLOSE, A_ARCHIVE, "after.txt")
    # Parent directory lost is gone and not named in the journal.
    deleted("lost/x.txt")
    # Still present as a free MFT entry (stage mft) or in use: no record.
    deleted("late.txt")
    deleted("docs/report-55-quarterly-figures.txt")
    e = f("stay.txt")
    j.v2(ref(e), parent_ref(e), DATA_EXTEND | CLOSE, A_ARCHIVE, e["name"])
    # Record with a wrong USN field (remnant of an earlier journal): does not count.
    e = dict(f("stay.txt"))
    e["seq"] += 9
    pos = len(j.buf)
    j.v2(ref(e), parent_ref(e), FILE_DELETE | CLOSE, A_ARCHIVE, "ghost.txt")
    struct.pack_into("<q", j.buf, pos + 0x18, j.base + pos + 4096)

    assert len(j.buf) <= room, (len(j.buf), room)
    buf = bytes(j.buf).ljust(room, b"\0")
    pos = 0
    for vcn, n, lcn in alloc:
        fs.write(lcn * fs.cluster, buf[pos:pos + n * fs.cluster])
        pos += n * fs.cluster
    print(f"$J: {len(j.buf)} bytes at offset {base}, allocated {room}")


# ------------------------------------------------------------------- $LogFile

PAGE = 4096
DATA_OFF = 0x40
OP_INIT_FRS, OP_ADD_ROOT, OP_DEL_ROOT, OP_ADD_ALLOC, OP_DEL_ALLOC, OP_UPDATE_RESIDENT = (
    0x02, 0x0C, 0x0D, 0x0E, 0x0F, 0x07)


def protect(page, sig, usn=0x0102):
    """Create the update sequence: signature, fixup array at 0x28, replace sector ends."""
    page = bytearray(page)
    cnt = len(page) // SECTOR + 1
    page[0:4] = sig
    struct.pack_into("<HH", page, 4, 0x1E if sig == b"RSTR" else 0x28, cnt)
    ofs = struct.unpack_from("<H", page, 4)[0]
    struct.pack_into("<H", page, ofs, usn)
    for i in range(1, cnt):
        page[ofs + 2 * i:ofs + 2 * i + 2] = page[i * SECTOR - 2:i * SECTOR]
        struct.pack_into("<H", page, i * SECTOR - 2, usn)
    return bytes(page)


class Log:
    def __init__(self, size, major):
        self.size = size
        self.major = major
        self.first = (0x22 if major >= 2 else 4) * PAGE
        self.file_bits = size.bit_length() - 3
        self.seq = 5
        self.pages = {}
        self.pos = self.first + DATA_OFF
        self.last_lsn = 0

    def page(self, off):
        return self.pages.setdefault(off, bytearray(PAGE))

    def put(self, client):
        """Appends a client record; the data continues across page boundaries."""
        if self.pos % PAGE < DATA_OFF:
            self.pos = self.pos // PAGE * PAGE + DATA_OFF
        if PAGE - self.pos % PAGE < 0x30:
            self.pos = (self.pos // PAGE + 1) * PAGE + DATA_OFF
        lsn = self.seq << self.file_bits | self.pos >> 3
        po, q = self.pos // PAGE * PAGE, self.pos % PAGE
        multi = q + 0x30 + len(client) > PAGE
        hdr = struct.pack("<QQQIHHIIH6x", lsn, self.last_lsn, self.last_lsn, len(client), 0, 0,
                          1, 0x18, 1 if multi else 0)
        self.page(po)[q:q + 0x30] = hdr
        q += 0x30
        rest = client
        while True:
            n = min(len(rest), PAGE - q)
            p = self.page(po)
            p[q:q + n] = rest[:n]
            struct.pack_into("<Q", p, 8, lsn)  # last LSN of the page
            rest = rest[n:]
            if not rest:
                struct.pack_into("<I", p, 0x10, 1)  # a record ends on this page
                struct.pack_into("<H", p, 0x18, (q + n + 7) & ~7)
                struct.pack_into("<Q", p, 0x20, lsn)
                break
            po += PAGE
            q = DATA_OFF
        self.pos = po + ((q + n + 7) & ~7)
        self.last_lsn = lsn
        return lsn

    def op(self, fs, redo_op, undo_op, redo, undo, rec_no=0, vcn=None):
        """NTFS log record: header 0x20 + one LCN, then redo and undo data."""
        pos = rec_no * fs.rec_size
        tvcn = pos // fs.cluster if vcn is None else vcn
        coff = (pos % fs.cluster) // SECTOR if vcn is None else 0
        ro = 0x28
        uo = ro + ((len(redo) + 7) & ~7)
        hdr = struct.pack("<HHHHHHHHHHHHQQ", redo_op, undo_op, ro, len(redo), uo, len(undo),
                          0x18, 1, 0, 0, coff, 0, tvcn, 0x1000 + tvcn)
        body = hdr + redo.ljust((len(redo) + 7) & ~7, b"\0") + undo
        return self.put(body.ljust((len(body) + 7) & ~7, b"\0"))

    def image(self):
        out = bytearray(b"\xff" * self.size)
        seq_bits = 67 - self.size.bit_length()
        for i in range(2):
            r = bytearray(PAGE)
            struct.pack_into("<IIHHH", r, 0x10, PAGE, PAGE, 0x30, 1 if self.major < 2 else 0,
                             self.major)
            # Restart area: current LSN, 1 client, sequence bits, length, file size,
            # record header length, data offset of the pages.
            struct.pack_into("<QHHHHIHHQIHHI", r, 0x30, self.last_lsn - i, 1, 0xFFFF, 0, 0,
                             seq_bits, 0xE0, 0x40, self.size, 0, 0x30, DATA_OFF, 1)
            struct.pack_into("<QQHHHH", r, 0x70, self.last_lsn, self.last_lsn, 0xFFFF, 0xFFFF,
                             1, 0)
            r[0x70 + 0x1C:0x70 + 0x20] = struct.pack("<I", 8)
            r[0x70 + 0x20:0x70 + 0x28] = "NTFS".encode("utf-16-le")
            out[i * PAGE:(i + 1) * PAGE] = protect(r, b"RSTR")
        for off, p in self.pages.items():
            struct.pack_into("<HH", p, 0x14, 1, 1)
            out[off:off + PAGE] = protect(p, b"RCRD")
        return out


def index_entry(e, name=None, t=T0 + 777):
    """Index entry of an $I30 index from the file's $FILE_NAME."""
    fn = bytearray.fromhex(e["file_name"])
    if name is not None:
        nm = name.encode("utf-16-le")
        fn = fn[:0x42] + nm
        fn[0x40] = len(name)
    for i in range(4):
        struct.pack_into("<Q", fn, 8 + 8 * i, filetime(t + i))
    n = (0x10 + len(fn) + 7) & ~7
    return (struct.pack("<QHHI", ref(e), n, len(fn), 0) + fn).ljust(n, b"\0")


def logfile(image, js):
    fs = Ntfs(image)
    before = json.load(open(js))
    lf = fs.files()[2]
    data = [a for a in lf["attrs"] if a["type"] == 0x80 and a["name"] == ""][0]
    size = data["size"]
    assert size >= 0x40 * PAGE and all(r[2] is not None for r in data["runs"])
    log = Log(size, 2)

    def f(path):
        return before[path]

    proj = f("proj")
    # Filler records so later records cross page boundaries.
    for i in range(20):
        log.op(fs, OP_UPDATE_RESIDENT, OP_UPDATE_RESIDENT, bytes([i]) * 72, bytes(72), 30 + i)
    # log-a: entry removed from the index root; the entry is in the undo data.
    e = f("proj/log-a.txt")
    log.op(fs, OP_DEL_ROOT, OP_ADD_ROOT, b"", index_entry(e), proj["rec"])
    # log-b: new MFT entry as a whole (redo); the record crosses a page boundary.
    e = f("proj/log-b.txt")
    while PAGE - log.pos % PAGE > 0x30 + 0x28 + 200:
        log.op(fs, OP_UPDATE_RESIDENT, OP_UPDATE_RESIDENT, b"\x77" * 120, bytes(120), 31)
    start = log.pos
    log.op(fs, OP_INIT_FRS, 0, bytes.fromhex(e["record"]), b"", e["rec"])
    assert start // PAGE != (log.pos - 1) // PAGE, "log-b does not cross a page boundary"
    # log-c: created, later renamed (old entry removed, new one added): the last name counts.
    e = f("proj/log-c.txt")
    log.op(fs, OP_ADD_ALLOC, OP_DEL_ALLOC, index_entry(e), b"", vcn=0)
    log.op(fs, OP_DEL_ALLOC, OP_ADD_ALLOC, b"", index_entry(e), vcn=0)
    log.op(fs, OP_ADD_ALLOC, OP_DEL_ALLOC, index_entry(e, "log-c-renamed.txt", T0 + 900), b"",
           vcn=0)
    # Allocated file and file from stage mft: no record.
    log.op(fs, OP_ADD_ROOT, OP_DEL_ROOT, index_entry(f("stay.txt")), b"", 5)
    log.op(fs, OP_DEL_ROOT, OP_ADD_ROOT, b"", index_entry(f("late.txt")), 5)
    # File already named by the journal ($UsnJrnl): stays with stage usn.
    e = f("docs/report-10-quarterly-figures.txt")
    log.op(fs, OP_DEL_ALLOC, OP_ADD_ALLOC, b"", index_entry(e), vcn=0)
    # Directory logdir: its name appears only here and resolves logdir/y.txt.
    log.op(fs, OP_DEL_ROOT, OP_ADD_ROOT, b"", index_entry(f("logdir")), 5)
    log.op(fs, OP_DEL_ROOT, OP_ADD_ROOT, b"", index_entry(f("logdir/y.txt")), f("logdir")["rec"])
    end = log.pos
    # Page from an earlier wrap-around: record whose LSN does not match its position.
    e = dict(f("stay.txt"))
    e["seq"] += 3
    stale = (end // PAGE + 3) * PAGE
    log.pos = stale + DATA_OFF
    log.op(fs, OP_DEL_ROOT, OP_ADD_ROOT, b"", index_entry(e, "stale.txt"), 5)
    p = log.pages.pop(stale)
    log.pages[stale + 2 * PAGE] = p
    # Page copy before the first log page (version 2.0: file offset at 0x3C).
    e = f("proj/log-d.txt")
    tail = (end // PAGE + 8) * PAGE
    log.pos = tail + DATA_OFF
    log.op(fs, OP_DEL_ROOT, OP_ADD_ROOT, b"", index_entry(e), proj["rec"])
    p = log.pages.pop(tail)
    struct.pack_into("<I", p, 0x3C, tail)
    log.pages[2 * PAGE] = p
    buf = log.image()
    pos = 0
    for vcn, n, lcn in data["runs"]:
        fs.write(lcn * fs.cluster, buf[pos:pos + n * fs.cluster])
        pos += n * fs.cluster
    print(f"$LogFile: {size} bytes, {len(log.pages)} pages, version 2.0")


if __name__ == "__main__":
    {"dump": dump, "check": check, "usn": usn, "logfile": logfile}[sys.argv[1]](sys.argv[2], sys.argv[3])
