#!/usr/bin/env python3
"""Generates synthetic registry hives (regf) for the descriptions under
windows/Microsoft.Windows.Registry (ADR 0039). Usage: make_registry_fixtures.py <catalog-dir>

Own writer following the public format description: base block, one hive bin, cells for
keys (nk), subkey lists (lf), value lists and values (vk, data up to 4 bytes in the
offset field). All values are made up (computer LANTERN-PC, user quorvin, synthetic SIDs,
addresses from 192.0.2.0/24).
"""
import struct, sys, codecs
from datetime import datetime, timezone
from pathlib import Path

REG_SZ, REG_EXPAND_SZ, REG_BINARY, REG_DWORD, REG_MULTI_SZ, REG_QWORD = 1, 2, 3, 4, 7, 11
SID_USER = "S-1-5-21-1000000001-1000000002-1000000003-1001"


def ft(iso):
    dt = datetime.fromisoformat(iso).replace(tzinfo=timezone.utc)
    return int(dt.timestamp() * 10_000_000) + 116444736000000000


def sz(s):
    return (s + "\0").encode("utf-16-le")


def val(name, ty, data):
    if ty in (REG_SZ, REG_EXPAND_SZ):
        raw = sz(data)
    elif ty == REG_MULTI_SZ:
        raw = "".join(x + "\0" for x in data).encode("utf-16-le") + b"\0\0"
    elif ty == REG_DWORD:
        raw = struct.pack("<I", data)
    elif ty == REG_QWORD:
        raw = struct.pack("<Q", data)
    else:
        raw = bytes(data)
    return (name, ty, raw)


class Writer:
    def __init__(self, when):
        self.cells = bytearray()
        self.when = ft(when)

    def alloc(self, data):
        size = (len(data) + 4 + 7) // 8 * 8
        off = 32 + len(self.cells)  # after the hbin header
        self.cells += struct.pack("<i", -size) + data + bytes(size - 4 - len(data))
        return off

    def key(self, name, values, subkeys, written, root=False):
        """subkeys: [(name, values, subkeys, written)]"""
        sub_offs = []
        for sn, sv, ss, sw in sorted(subkeys, key=lambda k: k[0].upper()):
            sub_offs.append((sn, self.key(sn, sv, ss, sw)))
        sub_list = 0xFFFFFFFF
        if sub_offs:
            lf = b"lf" + struct.pack("<H", len(sub_offs))
            for sn, o in sub_offs:
                lf += struct.pack("<I", o) + (sn.encode("latin-1", "replace") + b"\0\0\0\0")[:4]
            sub_list = self.alloc(lf)
        val_list = 0xFFFFFFFF
        if values:
            offs = []
            for vn, ty, raw in values:
                nb = vn.encode("latin-1")
                if len(raw) <= 4:
                    size, doff = len(raw) | 0x80000000, struct.unpack("<I", raw.ljust(4, b"\0"))[0]
                else:
                    size, doff = len(raw), self.alloc(raw)
                vk = b"vk" + struct.pack("<HIIIHH", len(nb), size, doff, ty, 1, 0) + nb
                offs.append(self.alloc(vk))
            val_list = self.alloc(b"".join(struct.pack("<I", o) for o in offs))
        nb = name.encode("latin-1")
        flags = 0x20 | (0x0C if root else 0)
        if root:
            # Root at a fixed place (reserved in advance), as in real hives: its offset does not change
            # when keys are added.
            nk = self.nk(flags, written, sub_offs, sub_list, values, val_list, nb)
            self.cells[4:4 + len(nk)] = nk
            return 32
        return self.alloc(self.nk(flags, written, sub_offs, sub_list, values, val_list, nb))

    @staticmethod
    def nk(flags, written, sub_offs, sub_list, values, val_list, nb):
        return (b"nk" + struct.pack("<HQII", flags, ft(written), 0, 0)
                + struct.pack("<IIII", len(sub_offs), 0, sub_list, 0xFFFFFFFF)
                + struct.pack("<II", len(values), val_list)
                + struct.pack("<II", 0xFFFFFFFF, 0xFFFFFFFF)
                + struct.pack("<IIIII", 0, 0, 0, 0, 0)
                + struct.pack("<HH", len(nb), 0) + nb)

    def write(self, path, root_name, tree, seq=(1, 1)):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(self.build(path.name, root_name, tree, seq))

    def build(self, name, root_name, tree, seq=(1, 1)):
        self.alloc(bytes(76 + len(root_name.encode("latin-1"))))  # room for the root (offset 32)
        root = self.key(root_name, tree[0], tree[1], tree[2], root=True)
        body = bytearray(self.cells)
        total = (32 + len(body) + 8 + 4095) // 4096 * 4096
        free = total - 32 - len(body)
        body += struct.pack("<i", free) + bytes(free - 4)
        hbin = b"hbin" + struct.pack("<IIQQI", 0, total, 0, self.when, 0) + body
        base = bytearray(4096)
        base[:4] = b"regf"
        struct.pack_into("<IIQIIIIII", base, 4, seq[0], seq[1], self.when, 1, 5, 0, 1, root, total)
        struct.pack_into("<I", base, 44, 1)
        nm = name.encode("utf-16-le")[:62]
        base[48:48 + len(nm)] = nm
        x = 0
        for i in range(127):
            x ^= struct.unpack_from("<I", base, 4 * i)[0]
        struct.pack_into("<I", base, 508, x)
        return bytes(base) + hbin


M32 = 0xFFFFFFFF


def marvin(data, seed=0x82EF4D887A4E55C5):
    """Marvin32 as in registry logs: 64-bit state (hi << 32 | lo)."""
    rotl = lambda x, n: ((x << n) | (x >> (32 - n))) & M32
    lo, hi = seed & M32, seed >> 32
    def blk(lo, hi):
        hi ^= lo; lo = rotl(lo, 20); lo = (lo + hi) & M32; hi = rotl(hi, 9)
        hi ^= lo; lo = rotl(lo, 27); lo = (lo + hi) & M32; hi = rotl(hi, 19)
        return lo, hi
    n = len(data) // 4
    for i in range(n):
        lo = (lo + struct.unpack_from("<I", data, 4 * i)[0]) & M32
        lo, hi = blk(lo, hi)
    fin = 0x80
    for b in reversed(data[4 * n:]):
        fin = (fin << 8) | b
    lo = (lo + fin) & M32
    lo, hi = blk(lo, hi)
    lo, hi = blk(lo, hi)
    return (hi << 32) | lo


def log_with(newer, seq):
    """Transaction log (format from Windows 8.1) with one entry: all hive bins of `newer` as
    dirty pages."""
    bins = newer[4096:]
    refs = struct.pack("<II", 0, len(bins))
    body = refs + bins
    size = (40 + len(body) + 511) // 512 * 512
    e = bytearray(size)
    e[:4] = b"HvLE"
    struct.pack_into("<IIIII", e, 4, size, 0, seq, len(bins), 1)
    e[40:40 + len(body)] = body
    struct.pack_into("<Q", e, 24, marvin(bytes(e[40:])))
    struct.pack_into("<Q", e, 32, marvin(bytes(e[:32])))
    head = bytearray(newer[:512])
    struct.pack_into("<II", head, 4, seq, seq)
    return bytes(head) + bytes(e)


def ua(name, count, focus, focus_ms, last):
    data = bytearray(72)
    struct.pack_into("<IIII", data, 0, 0, count, focus, focus_ms)
    struct.pack_into("<Q", data, 60, ft(last) if last else 0)
    return val(codecs.encode(name, "rot13"), REG_BINARY, data)


def sam_f(rid, last_login, pw_set, failed, logons, last_failed=None, flags=0x0010):
    f = bytearray(80)
    struct.pack_into("<HH", f, 0, 2, 1)
    struct.pack_into("<Q", f, 0x08, ft(last_login) if last_login else 0)
    struct.pack_into("<Q", f, 0x18, ft(pw_set))
    struct.pack_into("<Q", f, 0x20, 0x7FFFFFFFFFFFFFFF)
    struct.pack_into("<Q", f, 0x28, ft(last_failed) if last_failed else 0)
    struct.pack_into("<IxxxxHxxxxxxHH", f, 0x30, rid, flags, failed, logons)
    return val("F", REG_BINARY, f)


def sam_v(username, full_name, comment):
    """V: 17 entries (offset, length, unknown) from 0, data from 0xCC; name/full name/comment at 1–3."""
    head = bytearray(0xCC)
    data = bytearray()
    for i, t in [(1, username), (2, full_name), (3, comment)]:
        b = t.encode("utf-16-le")
        struct.pack_into("<III", head, 12 * i, len(data), len(b), 0)
        data += b + bytes(-len(b) % 4)
    return val("V", REG_BINARY, head + data)


def pidl(*parts):
    """Shell item list: My Computer, drive, then folder/file (short name ASCII from offset 14)."""
    out = bytearray()
    root = bytes([0x14, 0, 0x1F, 0x50]) + bytes.fromhex("e04fd020ea3a6910a2d808002b30309d")
    out += root
    drive = bytes([0, 0, 0x2F]) + (parts[0] + "\\").encode() + bytes(1)
    out += bytes([len(drive)]) + drive[1:]
    for i, name in enumerate(parts[1:]):
        cls = 0x32 if i == len(parts) - 2 and "." in name else 0x31
        item = bytearray(14)
        item[2] = cls
        item += name.encode() + b"\0"
        item[0] = len(item)
        out += item
    return out + b"\0\0"


def mrulistex(*order):
    return val("MRUListEx", REG_BINARY, b"".join(struct.pack("<I", n) for n in order) + b"\xff\xff\xff\xff")


def main():
    cat = Path(sys.argv[1]) / "fixtures/Microsoft.Windows.Registry/seed"
    t = "2026-10-19T08:00:00"
    # SYSTEM
    bam = bytearray(24)
    struct.pack_into("<Q", bam, 0, ft("2026-10-19T08:04:56"))
    bam2 = bytearray(24)
    struct.pack_into("<Q", bam2, 0, ft("2026-10-19T08:05:13"))
    services = [
        ("lanternsvc", [val("ImagePath", REG_EXPAND_SZ, "C:\\Windows\\System32\\lanternsvc.exe"),
                        val("Start", REG_DWORD, 2), val("Type", REG_DWORD, 16),
                        val("ObjectName", REG_SZ, "LocalSystem"), val("DisplayName", REG_SZ, "Lantern Update Service")],
         [], "2026-10-19T08:05:12"),
        ("Tcpip", [val("ImagePath", REG_EXPAND_SZ, "System32\\drivers\\tcpip.sys"), val("Start", REG_DWORD, 0),
                   val("Type", REG_DWORD, 1), val("DisplayName", REG_SZ, "@todo.dll,-1")], [], t),
        ("bam", [], [("State", [], [("UserSettings", [], [(SID_USER, [
            val("Version", REG_DWORD, 1), val("SequenceNumber", REG_DWORD, 4),
            val("\\Device\\HarddiskVolume3\\Windows\\System32\\cmd.exe", REG_BINARY, bam),
            val("\\Device\\HarddiskVolume3\\Windows\\System32\\lanternsvc.exe", REG_BINARY, bam2)],
            [], "2026-10-19T08:05:13")], t)], t)], t),
    ]
    cs = [
        ("Services", [], services, t),
        ("Control", [], [("ComputerName", [], [("ComputerName", [val("ComputerName", REG_SZ, "LANTERN-PC")], [], t)], t),
                         ("TimeZoneInformation", [val("TimeZoneKeyName", REG_SZ, "W. Europe Standard Time"),
                                                  val("Bias", REG_DWORD, 0xFFFFFFC4)], [], t)], t),
        ("Enum", [], [("USBSTOR", [], [("Disk&Ven_Kite&Prod_Flyer&Rev_1.00", [], [
            ("7&1a2b3c4d&0", [val("FriendlyName", REG_SZ, "Kite Flyer USB Device"),
                              val("DeviceDesc", REG_SZ, "@disk.inf,%disk_devdesc%;Disk drive")], [], "2026-10-19T07:55:20")],
            "2026-10-19T07:55:20")], t)], t),
    ]
    system = ([], [("Select", [val("Current", REG_DWORD, 1), val("Default", REG_DWORD, 1)], [], t),
                   ("ControlSet001", [], cs, t)], t)
    # Primary file not written cleanly (sequence 3/2); another USB stick is only in the log.
    primary = Writer(t).build("SYSTEM", "ROOT", system, seq=(3, 2))
    usb = cs[2][2][0][2]
    usb.append(("Disk&Ven_Lantern&Prod_Pocket&Rev_2.00", [], [
        ("LP0042&0", [val("FriendlyName", REG_SZ, "Lantern Pocket USB Device")], [], "2026-10-19T08:15:03")],
        "2026-10-19T08:15:03"))
    newer = Writer(t).build("SYSTEM", "ROOT", system, seq=(3, 3))
    out = cat / "Windows/System32/config"
    out.mkdir(parents=True, exist_ok=True)
    (out / "SYSTEM").write_bytes(primary)
    (out / "SYSTEM.LOG1").write_bytes(log_with(newer, 2))
    # SOFTWARE
    Writer(t).write(cat / "Windows/System32/config/SOFTWARE", "ROOT", ([], [
        ("Microsoft", [], [
            ("Windows", [], [("CurrentVersion", [], [
                ("Run", [val("Lantern Helper", REG_SZ, "\"C:\\Program Files\\Lantern\\helper.exe\" -tray")], [], "2026-10-19T08:05:40")], t)], t),
            ("Windows NT", [], [("CurrentVersion", [
                val("ProductName", REG_SZ, "Windows 10 Pro"), val("CurrentBuild", REG_SZ, "19045"),
                val("DisplayVersion", REG_SZ, "22H2"), val("RegisteredOwner", REG_SZ, "quorvin"),
                val("InstallDate", REG_DWORD, 1789725600)], [
                ("Image File Execution Options", [], [
                    ("sethc.exe", [val("Debugger", REG_SZ, "C:\\Windows\\System32\\cmd.exe")], [], "2026-10-19T08:08:15"),
                    ("lantern.exe", [val("DisableHeapLookaside", REG_DWORD, 1)], [], t)], t),
                ("SilentProcessExit", [], [
                    ("notepad.exe", [val("ReportingMode", REG_DWORD, 1),
                                     val("MonitorProcess", REG_SZ, "C:\\Users\\Public\\kites.exe")], [], "2026-10-19T08:08:40")], t),
                ], t)], t),
        ], t)], t))
    # NTUSER.DAT
    sysint = ("Sysinternals", [], [
        ("PsExec", [val("EulaAccepted", REG_DWORD, 1)], [], "2026-10-19T08:03:10"),
        ("SDelete", [val("EulaAccepted", REG_DWORD, 1)], [], "2026-10-19T08:07:22"),
    ], "2026-10-19T08:07:22")
    count = [ua("C:\\Windows\\System32\\cmd.exe", 3, 2, 45000, "2026-10-19T08:04:55"),
             ua("{6D809377-6AF0-444B-8957-A3773F02200E}\\Lantern\\lantern.exe", 1, 1, 1200, "2026-10-19T08:01:02"),
             ua("UEME_CTLSESSION", 0, 0, 0, None)]
    Writer(t).write(cat / "Users/quorvin/NTUSER.DAT", "ROOT", ([], [
        ("Software", [], [sysint, ("Microsoft", [], [("Windows", [], [("CurrentVersion", [], [
            ("Run", [val("kites", REG_SZ, "C:\\Users\\quorvin\\AppData\\Local\\kites.exe")], [], "2026-10-19T08:06:00"),
            ("Explorer", [], [
                ("UserAssist", [], [("{CEBFF5CD-ACE2-4F4F-9178-9926F41749EA}", [], [("Count", count, [], "2026-10-19T08:04:55")], t)], t),
                ("RunMRU", [val("a", REG_SZ, "cmd\\1"), val("b", REG_SZ, "\\\\192.0.2.77\\drop\\1"), val("MRUList", REG_SZ, "ba")], [], "2026-10-19T08:04:50"),
                ("TypedPaths", [val("url1", REG_SZ, "\\\\192.0.2.77\\drop"), val("url2", REG_SZ, "C:\\Users\\quorvin\\Documents")], [], "2026-10-19T08:04:40"),
                ("ComDlg32", [], [
                    ("OpenSavePidlMRU", [], [
                        ("xlsx", [val("0", REG_BINARY, pidl("C:", "Users", "quorvin", "Documents", "kites.xlsx")),
                                  val("1", REG_BINARY, pidl("D:", "old", "budget.xlsx")),
                                  mrulistex(1, 0)], [], "2026-10-19T08:09:30"),
                        ("*", [val("0", REG_BINARY, pidl("C:", "Users", "quorvin", "Documents", "kites.xlsx")),
                               val("1", REG_BINARY, pidl("D:", "old", "budget.xlsx")),
                               mrulistex(1, 0)], [], "2026-10-19T08:09:30")], t),
                    ("LastVisitedPidlMRU", [
                        val("0", REG_BINARY, "EXCEL.EXE\0".encode("utf-16-le") + pidl("D:", "old")),
                        val("1", REG_BINARY, "notepad.exe\0".encode("utf-16-le") + pidl("C:", "Users", "quorvin", "Desktop")),
                        mrulistex(0, 1)], [], "2026-10-19T08:09:30"),
                ], t),
            ], t)], t)], t)], t)], t)], t))
    # SAM: one local account with logons, Administrator disabled, never logged on.
    users = [
        ("000001F4", [sam_f(500, None, "2026-09-01T10:00:00", 0, 0, flags=0x0211),
                      sam_v("Administrator", "", "Built-in account for administering the computer/domain")], [], t),
        ("000003E9", [sam_f(1001, "2026-10-19T07:58:41", "2026-09-02T12:30:00", 2, 24,
                            last_failed="2026-10-19T07:58:20"),
                      sam_v("quorvin", "Quorvin Lantern", ""),
                      val("InternetUserName", REG_BINARY, "quorvin@example.org\0".encode("utf-16-le"))],
         [], "2026-10-19T07:58:41"),
        ("Names", [], [("quorvin", [], [], t), ("Administrator", [], [], t)], t),
    ]
    Writer(t).write(cat / "Windows/System32/config/SAM", "ROOT", ([], [
        ("SAM", [], [("Domains", [], [("Account", [], [("Users", [], users, t)], t)], t)], t)], t))
    # Amcache.hve
    Writer(t).write(cat / "Windows/appcompat/Programs/Amcache.hve", "{11517B7C-E79D-4e20-961B-75A811715ADD}", ([], [
        ("Root", [], [("InventoryApplicationFile", [], [
            ("lanternsvc.exe|8d1c4e2f0a3b5d6c", [
                val("LowerCaseLongPath", REG_SZ, "c:\\windows\\system32\\lanternsvc.exe"),
                val("FileId", REG_SZ, "00004a1f0c6d2e8b9a7c5d3e1f0a2b4c6d8e0f1a2b3c"),
                val("Size", REG_QWORD, 7168), val("LinkDate", REG_SZ, "10/18/2026 22:14:03"),
                val("Name", REG_SZ, "lanternsvc.exe"), val("Publisher", REG_SZ, ""),
                val("ProductName", REG_SZ, ""), val("Version", REG_SZ, "")], [], "2026-10-19T08:05:14"),
        ], t)], t)], t))


if __name__ == "__main__":
    main()
