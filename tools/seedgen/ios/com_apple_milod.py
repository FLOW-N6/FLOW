"""milod (iOS 26) fixture: mobile/Library/com.apple.milod/milo.db (Core Data, "microlocation" daemon).

Structure from `flowN6 inspect` of an iOS 26.3 device: ZULASSOCIATEDSTATEMO (Wi-Fi association state samples with the
access point MAC as 12 hex digits, band, channel, Cocoa timestamp) pointing via ZLOI to ZULLOIMO (location of interest,
ZLOITYPE e.g. "home"). Values are invented.
"""

from seedlib import cocoa, sqlite_db_v, t, write_synth_truth

PACKAGES: list[str] = []          # no seed truth; value checks are written by generate()
PKG = "com.apple.milod"
VER = "26.3"
DB = "private/var/mobile/Library/com.apple.milod/milo.db"

DDL = """
CREATE TABLE ZULLOIMO (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZCUSTOMLOI INTEGER, ZLASTSEENTIMESTAMP FLOAT,
  ZLOIGROUPID VARCHAR, ZLOIID VARCHAR, ZLOITYPE VARCHAR);
CREATE TABLE ZULASSOCIATEDSTATEMO (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZBAND INTEGER, ZCHANNEL INTEGER,
  ZISASSOCIATED INTEGER, ZLOI INTEGER, ZTIMESTAMP FLOAT, ZLOIID_DEPRECATED VARCHAR, ZMACADDRESS VARCHAR);
"""


def generate() -> None:
    loi = "00000000-0000-4000-8000-00000000c001"
    sqlite_db_v(PKG, VER, DB, DDL, {
        "ZULLOIMO": [{"Z_PK": 4, "Z_ENT": 10, "Z_OPT": 3, "ZCUSTOMLOI": None, "ZLASTSEENTIMESTAMP": cocoa(t(20, 22, 0, month=9)),
                      "ZLOIGROUPID": loi, "ZLOIID": loi, "ZLOITYPE": "home"}],
        "ZULASSOCIATEDSTATEMO": [
            {"Z_PK": 12, "Z_ENT": 2, "Z_OPT": 1, "ZBAND": 6, "ZCHANNEL": 37, "ZISASSOCIATED": 1, "ZLOI": 4,
             "ZTIMESTAMP": cocoa(t(20, 19, 15, 30, month=9)), "ZMACADDRESS": "02005e0000a1"},
            {"Z_PK": 13, "Z_ENT": 2, "Z_OPT": 1, "ZBAND": 2, "ZCHANNEL": 0, "ZISASSOCIATED": 0, "ZLOI": 4,
             "ZTIMESTAMP": cocoa(t(20, 21, 2, 0, month=9)), "ZMACADDRESS": "02005e0000b2"},
        ],
    })
    aid = "ios/com.apple.milod/wifi_association"
    write_synth_truth(PKG, VER, [aid], [
        {"artifact": aid, "match": {"id": "12"}, "expect": {
            "timestamp": "2026-09-20T19:15:30Z", "bssid": "02:00:5e:00:00:a1", "associated": True, "band": 6, "channel": 37,
            "loi_type": "home", "loi_id": loi, "loi_last_seen": "2026-09-20T22:00:00Z"}},
        {"artifact": aid, "match": {"id": "13"}, "expect": {"timestamp": "2026-09-20T21:02:00Z", "associated": False, "bssid": "02:00:5e:00:00:b2"}},
    ])


if __name__ == "__main__":
    generate()
