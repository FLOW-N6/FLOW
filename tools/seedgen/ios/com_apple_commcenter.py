"""CommCenter fixtures: com.apple.commcenter.data.plist (keys as used by iLEAPP simInfo.py) and
DataUsage.sqlite (columns as used by iLEAPP DataUsage.py / Plaso ios_datausage.py)."""

from seedlib import PHONES, cocoa, plist_file, sqlite_db, t, unix

PACKAGES = ["com.apple.commcenter"]


DDL = """
CREATE TABLE ZPROCESS (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZFIRSTTIMESTAMP TIMESTAMP, ZTIMESTAMP TIMESTAMP,
  ZBUNDLENAME VARCHAR, ZPROCNAME VARCHAR);
CREATE TABLE ZLIVEUSAGE (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZKIND INTEGER, ZMETADATA INTEGER, ZTAG INTEGER,
  ZHASPROCESS INTEGER, ZTIMESTAMP TIMESTAMP, ZWIFIIN FLOAT, ZWIFIOUT FLOAT, ZWWANIN FLOAT, ZWWANOUT FLOAT);
"""


def generate() -> None:
    procs = [("com.apple.mobilesafari", "MobileSafari"), ("com.apple.Maps", "Maps"), (None, "mDNSResponder")]
    sqlite_db("com.apple.commcenter", "private/var/wireless/Library/Databases/DataUsage.sqlite", DDL, {
        "ZPROCESS": [{"Z_PK": i, "Z_ENT": 9, "Z_OPT": 1, "ZFIRSTTIMESTAMP": cocoa(t(1, 6, month=2)), "ZTIMESTAMP": cocoa(t(20, 6 + i, month=5)),
                      "ZBUNDLENAME": b, "ZPROCNAME": p} for i, (b, p) in enumerate(procs, 1)],
        "ZLIVEUSAGE": [{"Z_PK": i, "Z_ENT": 4, "Z_OPT": 1, "ZKIND": 0, "ZMETADATA": 0, "ZTAG": 0, "ZHASPROCESS": i,
                        "ZTIMESTAMP": cocoa(t(20, 6 + i, month=5)), "ZWIFIIN": 10240.0 * i, "ZWIFIOUT": 2048.0 * i,
                        "ZWWANIN": 512.0 * i, "ZWWANOUT": 128.0 * i} for i in (1, 2, 3)]
                      + [{"Z_PK": 4, "Z_ENT": 4, "Z_OPT": 1, "ZKIND": 257, "ZHASPROCESS": 1, "ZTIMESTAMP": cocoa(t(20, 9, month=5)),
                          "ZWIFIIN": 0.0, "ZWIFIOUT": 0.0, "ZWWANIN": 0.0, "ZWWANOUT": 0.0}],
    })
    plist_file("com.apple.commcenter", "private/var/wireless/Library/Preferences/com.apple.commcenter.data.plist", {
        "PersonalWallet": {
            "00000000-0000-4000-8000-000000000a01": {
                "info": {"ts": unix(t(5, 10, month=1)), "mdn": PHONES[4], "esim": False, "type": "physical", "cb_id": "com.example.carrier",
                         "label-id": "00000000-0000-4000-8000-000000000a11", "label-id-confirmed": True, "cb_ver": "61.0"},
            },
            "00000000-0000-4000-8000-000000000a02": {
                "info": {"ts": unix(t(6, 10, month=1)), "mdn": PHONES[3], "esim": True, "type": "esim", "cb_id": "com.example.othercarrier",
                         "label-id": "00000000-0000-4000-8000-000000000a12", "label-id-confirmed": False, "cb_ver": "12.1"},
            },
        },
        "unique-sim-label-store": {
            "00000000-0000-4000-8000-000000000a11": {"ts": unix(t(5, 10, month=1)), "tag": "Primary", "text": "Primary"},
            "00000000-0000-4000-8000-000000000a12": {"ts": unix(t(6, 10, month=1)), "tag": "Business", "text": "Workshop line"},
        },
    })
