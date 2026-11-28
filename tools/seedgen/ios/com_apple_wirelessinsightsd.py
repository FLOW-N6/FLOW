"""wirelessinsightsd (iOS 26) fixture: wireless/wirelessinsightsd/FederatedMobility.sqlite (Core Data).

Structure from `flowN6 inspect` of an iOS 26.3 device: ZTSEVENT holds sub-entities (Z_ENT -> Z_PRIMARYKEY.Z_NAME:
TSEventCellChanged with ZFROMCELLGCI/ZTOCELLGCI, TSEventSignalStrengthChanged with ZFROMBARS/ZTOBARS, TSEventVisitEnded
with ZLATITUDE/ZLONGITUDE, TSEventVisitStarted with ZLATITUDE1/ZLONGITUDE1); each event points via ZEVENTOF to a
ZTSANOMALY (ZSTARTTIME Cocoa seconds) and stores ZTIMEUNTILANOMALY in seconds. Values are invented.
"""

from seedlib import cocoa, sqlite_db_v, t, write_synth_truth

PACKAGES: list[str] = []          # no seed truth; value checks are written by generate()
PKG = "com.apple.wirelessinsightsd"
VER = "26.3"
DB = "private/var/wireless/wirelessinsightsd/FederatedMobility.sqlite"

DDL = """
CREATE TABLE Z_PRIMARYKEY (Z_ENT INTEGER PRIMARY KEY, Z_NAME VARCHAR, Z_SUPER INTEGER, Z_MAX INTEGER);
CREATE TABLE ZTSANOMALY (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZDURATION INTEGER, ZTYPE INTEGER, ZSTARTTIME TIMESTAMP,
  ZHOMEPLMN VARCHAR);
CREATE TABLE ZTSEVENT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZTIMEUNTILANOMALY INTEGER, ZTYPE INTEGER, ZEVENTOF INTEGER,
  ZFROMBARS INTEGER, ZTOBARS INTEGER, ZACCURACY FLOAT, ZLATITUDE FLOAT, ZLONGITUDE FLOAT, ZACCURACY1 FLOAT, ZLATITUDE1 FLOAT,
  ZLONGITUDE1 FLOAT, ZFROMCELLGCI VARCHAR, ZTOCELLGCI VARCHAR, ZDETAILS BLOB);
"""


def ev(pk, ent, typ, until, **kw):
    r = {"Z_PK": pk, "Z_ENT": ent, "Z_OPT": 1, "ZTIMEUNTILANOMALY": until, "ZTYPE": typ, "ZEVENTOF": 20}
    r.update(kw)
    return r


def generate() -> None:
    start = t(14, 16, 30, 0, month=9)
    sqlite_db_v(PKG, VER, DB, DDL, {
        "Z_PRIMARYKEY": [{"Z_ENT": 12, "Z_NAME": "TSAnomaly", "Z_SUPER": 0, "Z_MAX": 20},
                         {"Z_ENT": 14, "Z_NAME": "TSEvent", "Z_SUPER": 0, "Z_MAX": 504},
                         {"Z_ENT": 15, "Z_NAME": "TSEventCellChanged", "Z_SUPER": 14, "Z_MAX": 0},
                         {"Z_ENT": 16, "Z_NAME": "TSEventSignalStrengthChanged", "Z_SUPER": 14, "Z_MAX": 0},
                         {"Z_ENT": 17, "Z_NAME": "TSEventVisitEnded", "Z_SUPER": 14, "Z_MAX": 0},
                         {"Z_ENT": 18, "Z_NAME": "TSEventVisitStarted", "Z_SUPER": 14, "Z_MAX": 0}],
        "ZTSANOMALY": [{"Z_PK": 20, "Z_ENT": 12, "Z_OPT": 1, "ZDURATION": 95, "ZTYPE": 2, "ZSTARTTIME": cocoa(start), "ZHOMEPLMN": "99901"}],
        "ZTSEVENT": [
            ev(501, 15, 1, 600, ZFROMCELLGCI="999.01.0000000.0000001001", ZTOCELLGCI="999.01.0000000.0000001002"),
            ev(502, 16, 2, 120, ZFROMBARS=4, ZTOBARS=1),
            ev(503, 17, 4, 900, ZACCURACY=35.5, ZLATITUDE=0.412345, ZLONGITUDE=0.523456),
            ev(504, 18, 3, 1500, ZACCURACY1=20.0, ZLATITUDE1=0.401234, ZLONGITUDE1=0.512345),
        ],
    })
    aid = "ios/com.apple.wirelessinsightsd/cell_events"
    write_synth_truth(PKG, VER, [aid], [
        {"artifact": aid, "match": {"id": "501"}, "expect": {
            "timestamp": "2026-09-14T16:20:00Z", "event": "TSEventCellChanged", "from_cell": "999.01.0000000.0000001001",
            "to_cell": "999.01.0000000.0000001002", "anomaly_start": "2026-09-14T16:30:00Z", "anomaly_type": 2,
            "anomaly_duration_s": 95, "home_plmn": "99901", "time_until_anomaly_s": 600, "latitude": None}},
        {"artifact": aid, "match": {"id": "502"}, "expect": {"event": "TSEventSignalStrengthChanged", "from_bars": 4, "to_bars": 1,
                                                          "timestamp": "2026-09-14T16:28:00Z"}},
        {"artifact": aid, "match": {"id": "503"}, "expect": {"event": "TSEventVisitEnded", "latitude": 0.412345, "longitude": 0.523456,
                                                          "accuracy_m": 35.5}},
        {"artifact": aid, "match": {"id": "504"}, "expect": {"event": "TSEventVisitStarted", "latitude": 0.401234, "longitude": 0.512345,
                                                          "accuracy_m": 20.0, "timestamp": "2026-09-14T16:05:00Z"}},
    ])


if __name__ == "__main__":
    generate()
