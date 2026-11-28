"""Linux glibc wtmp/btmp/utmp seed fixtures: 384-byte little-endian records as described in
catalog/formats/linux/glibc_utmp.ksy (Kaitai gallery, CC0-1.0) and Plaso plaso/parsers/utmp.yaml lines 43-83."""

import struct

from seedlib import bytes_file, t, unix

PACKAGES = ["utmp"]

# type, pid, line, id, user, host, exit, session, sec, usec, addr_v6, reserved
_FMT = "<ii32s4s32s256sIiIi16s20s"
assert struct.calcsize(_FMT) == 384


def rec(ut_type, pid, line, ident, user, host, when, ip=b"\x00" * 4, session=0, exit_=0):
    return struct.pack(_FMT, ut_type, pid, line.encode(), ident.encode(), user.encode(), host.encode(), exit_, session,
                       unix(when), 125000, ip + b"\x00" * 12, b"\x00" * 20)


def generate() -> None:
    doc_ip = bytes([192, 0, 2, 17])  # TEST-NET-1 (RFC 5737)
    wtmp = b"".join([
        rec(2, 0, "~", "~~", "reboot", "6.8.0-generic", t(19, 6, 0)),
        rec(1, 53, "~", "~~", "runlevel", "6.8.0-generic", t(19, 6, 0, 5)),
        rec(7, 1201, "tty1", "tty1", "quorvin", "", t(19, 7, 15), session=1201),
        rec(7, 1388, "pts/0", "ts/0", "quorvin", "lantern.example.org", t(19, 8, 2), ip=doc_ip, session=1388),
        rec(8, 1388, "pts/0", "", "", "", t(19, 9, 40)),
    ])
    bytes_file("utmp", "var/log/wtmp", wtmp)
    btmp = b"".join([
        rec(6, 2101, "ssh:notty", "", "admin", "lantern.example.org", t(20, 3, 11), ip=doc_ip),
        rec(6, 2102, "ssh:notty", "", "kestrin", "lantern.example.org", t(20, 3, 12), ip=doc_ip),
        rec(6, 2140, "ssh:notty", "", "quorvin", "lantern.example.org", t(20, 3, 15), ip=doc_ip),
    ])
    bytes_file("utmp", "var/log/btmp", btmp)
    utmp = b"".join([
        rec(2, 0, "~", "~~", "reboot", "6.8.0-generic", t(21, 6, 0)),
        rec(1, 53, "~", "~~", "runlevel", "6.8.0-generic", t(21, 6, 0, 5)),
        rec(7, 3001, "tty1", "tty1", "quorvin", "", t(21, 7, 0), session=3001),
    ])
    bytes_file("utmp", "var/run/utmp", utmp)
