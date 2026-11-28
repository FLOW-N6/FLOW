"""Fixtures for com.google.android.networkstack (IpMemoryStore): IpMemoryStoreV2.db.

NetworkAttributes rows of remembered networks: assignedV4Address as a signed 32-bit integer with the
first octet in the high byte, dnsAddresses as a sequence of (length byte, address bytes). Addresses are
from the documentation ranges (192.0.2.0/24, 198.51.100.0/24, 2001:db8::/32). All values synthetic.
"""

import ipaddress

from _common import report, sqlite_fixture, unix_ms

PKG = "com.google.android.networkstack"
DB = "data/user_de/0/com.google.android.networkstack/databases/IpMemoryStoreV2.db"

SCHEMA = """
CREATE TABLE NetworkAttributes (l2Key TEXT NOT NULL PRIMARY KEY NOT NULL, expiryDate BIGINT, assignedV4Address INTEGER,
  assignedV4AddressExpiry BIGINT, groupHint TEXT, dnsAddresses BLOB, mtu INTEGER DEFAULT -1);
CREATE TABLE PrivateData (l2Key TEXT NOT NULL, client TEXT NOT NULL, dataName TEXT NOT NULL, data BLOB NOT NULL,
  PRIMARY KEY (l2Key, client, dataName));
CREATE TABLE NetworkEvents (cluster TEXT NOT NULL, timestamp BIGINT, eventType INTEGER, expiry BIGINT);
"""


def v4(addr: str) -> int:
    n = int(ipaddress.IPv4Address(addr))
    return n - (1 << 32) if n >= 1 << 31 else n


def dns(*addrs: str) -> bytes:
    out = bytearray()
    for a in addrs:
        packed = ipaddress.ip_address(a).packed
        out += bytes([len(packed)]) + packed
    return bytes(out)


def main() -> None:
    rows = [
        dict(l2Key="seedL2Key0000001", expiryDate=unix_ms(9, 1, 8, 0, 0), assignedV4Address=v4("192.0.2.23"),
             assignedV4AddressExpiry=unix_ms(3, 2, 20, 0, 0), groupHint="seedGroupHint001",
             dnsAddresses=dns("192.0.2.1", "2001:db8::53"), mtu=1500),
        dict(l2Key="seedL2Key0000002", expiryDate=unix_ms(9, 3, 12, 0, 0), assignedV4Address=v4("198.51.100.7"),
             assignedV4AddressExpiry=unix_ms(3, 4, 12, 30, 0), groupHint="seedGroupHint001",
             dnsAddresses=dns("198.51.100.1"), mtu=-1),
        dict(l2Key="seedL2Key0000003", expiryDate=unix_ms(9, 5, 7, 0, 0), assignedV4Address=None,
             assignedV4AddressExpiry=None, groupHint=None, dnsAddresses=None, mtu=0),
    ]
    report([sqlite_fixture(PKG, DB, SCHEMA, {"NetworkAttributes": rows})])


if __name__ == "__main__":
    main()
