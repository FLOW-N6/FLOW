"""CallHistory.storedata fixture. Columns as used by iLEAPP scripts/artifacts/callHistory.py (MIT)."""

from seedlib import PHONES, cocoa, sqlite_db, t

PACKAGES = ["com.apple.mobilephone"]

DDL = """
CREATE TABLE ZCALLRECORD (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZANSWERED INTEGER, ZCALLTYPE INTEGER,
  ZDISCONNECTED_CAUSE INTEGER, ZFACE_TIME_DATA INTEGER, ZORIGINATED INTEGER, ZDATE TIMESTAMP, ZDURATION FLOAT,
  ZISO_COUNTRY_CODE VARCHAR, ZLOCATION VARCHAR, ZSERVICE_PROVIDER VARCHAR, ZADDRESS BLOB);
"""


def generate() -> None:
    rows = []
    spec = [  # (answered, type, cause, ft bytes, originated, when, duration, provider, address)
        (1, 1, 0, None, 1, t(4, 8, 30), 125.0, "com.apple.Telephony", PHONES[0]),
        (0, 1, 6, None, 0, t(4, 13, 2), 0.0, "com.apple.Telephony", PHONES[1]),
        (1, 16, 0, 40960, 0, t(5, 19, 45), 610.5, "com.apple.FaceTime", PHONES[2]),
        (1, 0, 0, None, 1, t(6, 7, 10), 42.0, "net.whatsapp.WhatsApp", PHONES[3]),
    ]
    for i, (ans, ctype, cause, ft, orig, when, dur, prov, addr) in enumerate(spec, 1):
        rows.append({"Z_PK": i, "Z_ENT": 2, "Z_OPT": 1, "ZANSWERED": ans, "ZCALLTYPE": ctype, "ZDISCONNECTED_CAUSE": cause,
                     "ZFACE_TIME_DATA": ft, "ZORIGINATED": orig, "ZDATE": cocoa(when), "ZDURATION": dur,
                     "ZISO_COUNTRY_CODE": "zz", "ZLOCATION": "Lumen Bay", "ZSERVICE_PROVIDER": prov, "ZADDRESS": addr})
    sqlite_db("com.apple.mobilephone", "private/var/mobile/Library/CallHistoryDB/CallHistory.storedata", DDL, {"ZCALLRECORD": rows})
