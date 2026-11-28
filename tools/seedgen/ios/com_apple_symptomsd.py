"""netusage.sqlite fixture. Columns as used by iLEAPP netusage.py (MIT) / Plaso ios_netusage.py."""

from seedlib import cocoa, sqlite_db, t

PACKAGES = ["com.apple.symptomsd"]

DDL = """
CREATE TABLE ZPROCESS (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZFIRSTTIMESTAMP TIMESTAMP, ZTIMESTAMP TIMESTAMP,
  ZBUNDLENAME VARCHAR, ZPROCNAME VARCHAR);
CREATE TABLE ZLIVEUSAGE (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZKIND INTEGER, ZHASPROCESS INTEGER, ZTIMESTAMP TIMESTAMP,
  ZWIFIIN FLOAT, ZWIFIOUT FLOAT, ZWWANIN FLOAT, ZWWANOUT FLOAT, ZWIREDIN FLOAT, ZWIREDOUT FLOAT);
CREATE TABLE ZNETWORKATTACHMENT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZKIND INTEGER, ZFIRSTTIMESTAMP TIMESTAMP,
  ZTIMESTAMP TIMESTAMP, ZIDENTIFIER VARCHAR);
CREATE TABLE ZLIVEROUTEPERF (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZCONNATTEMPTS INTEGER, ZCONNSUCCESSES INTEGER,
  ZPACKETSIN INTEGER, ZPACKETSOUT INTEGER, ZHASNETWORKATTACHMENT INTEGER, ZBYTESIN FLOAT, ZBYTESOUT FLOAT, ZTIMESTAMP TIMESTAMP);
"""


def generate() -> None:
    sqlite_db("com.apple.symptomsd", "private/var/networkd/db/netusage.sqlite", DDL, {
        "ZPROCESS": [{"Z_PK": 1, "Z_ENT": 9, "Z_OPT": 1, "ZFIRSTTIMESTAMP": cocoa(t(2, 6, month=2)), "ZTIMESTAMP": cocoa(t(21, 7, month=5)),
                      "ZBUNDLENAME": "com.apple.MobileSMS", "ZPROCNAME": "MobileSMS"},
                     {"Z_PK": 2, "Z_ENT": 9, "Z_OPT": 1, "ZFIRSTTIMESTAMP": cocoa(t(2, 6, month=2)), "ZTIMESTAMP": cocoa(t(21, 8, month=5)),
                      "ZBUNDLENAME": None, "ZPROCNAME": "nsurlsessiond"}],
        "ZLIVEUSAGE": [{"Z_PK": i, "Z_ENT": 4, "Z_OPT": 1, "ZKIND": 0, "ZHASPROCESS": i, "ZTIMESTAMP": cocoa(t(21, 6 + i, month=5)),
                        "ZWIFIIN": 4096.0 * i, "ZWIFIOUT": 1024.0 * i, "ZWWANIN": 0.0, "ZWWANOUT": 0.0, "ZWIREDIN": 0.0, "ZWIREDOUT": 0.0} for i in (1, 2)],
        "ZNETWORKATTACHMENT": [
            {"Z_PK": 1, "Z_ENT": 6, "Z_OPT": 1, "ZKIND": 1, "ZFIRSTTIMESTAMP": cocoa(t(1, 9, month=5)), "ZTIMESTAMP": cocoa(t(21, 9, month=5)),
             "ZIDENTIFIER": "LanternNet-0:0:5e:0:53:10"},
            {"Z_PK": 2, "Z_ENT": 6, "Z_OPT": 1, "ZKIND": 2, "ZFIRSTTIMESTAMP": cocoa(t(1, 9, month=2)), "ZTIMESTAMP": cocoa(t(21, 12, month=5)),
             "ZIDENTIFIER": "99901"},
        ],
        "ZLIVEROUTEPERF": [
            {"Z_PK": 1, "Z_ENT": 5, "Z_OPT": 1, "ZCONNATTEMPTS": 12, "ZCONNSUCCESSES": 11, "ZPACKETSIN": 900, "ZPACKETSOUT": 400,
             "ZHASNETWORKATTACHMENT": 1, "ZBYTESIN": 880000.0, "ZBYTESOUT": 120000.0, "ZTIMESTAMP": cocoa(t(21, 9, month=5))},
        ],
    })
