"""macOS utmpx seed fixture: 628-byte little-endian records as described in catalog/formats/macos/utmpx.ksy
(layout from Plaso plaso/parsers/utmp.yaml lines 171-203; signature record from utmpx.py lines 56-57)."""

import struct

from seedlib import bytes_file, t, unix

PACKAGES = ["utmpx"]

# user, terminal_id, line, pid, type, pad, sec, usec, host, pad
_FMT = "<256sI32sIhhii256s64s"
assert struct.calcsize(_FMT) == 628


def rec(user, tid, line, pid, ut_type, when, host="", usec=0):
    return struct.pack(_FMT, user.encode(), tid, line.encode(), pid, ut_type, 0, unix(when), usec, host.encode(), b"\x00" * 64)


def generate() -> None:
    data = b"".join([
        rec("utmpx-1.00", 0, "", 0, 10, t(22, 6, 0)),
        rec("", 0, "~", 1, 2, t(22, 6, 0)),
        rec("quorvin", 0x2F2F2F2F, "console", 412, 7, t(22, 6, 3), usec=250000),
        rec("quorvin", 0x30737474, "ttys000", 980, 7, t(22, 8, 30)),
        rec("quorvin", 0x30737474, "ttys000", 980, 8, t(22, 9, 0)),
    ])
    bytes_file("utmpx", "private/var/run/utmpx", data)
