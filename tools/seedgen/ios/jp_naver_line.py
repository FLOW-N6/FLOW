"""LINE (iOS) fixture: Line.sqlite. Tables/columns as used by iLEAPP scripts/artifacts/line.py (MIT)."""

from seedlib import NAMES, UUID1, sqlite_db, t, unix_ms

PACKAGES = ["jp.naver.line"]

DDL = """
CREATE TABLE ZUSER (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZMID VARCHAR, ZNAME VARCHAR);
CREATE TABLE ZMESSAGE (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZCHAT INTEGER, ZSENDER INTEGER,
  ZTIMESTAMP INTEGER, ZID VARCHAR, ZTEXT VARCHAR, ZCONTENTTYPE INTEGER);
"""


def generate() -> None:
    users = [{"Z_PK": i + 1, "ZMID": f"u000000000000000000000000000000{i + 1:02d}", "ZNAME": NAMES[i]} for i in range(2)]
    msgs = [
        (1, 1, "Train at seven?", t(13, 6, 40)),
        (2, None, "Yes, platform two.", t(13, 6, 41)),
        (3, 2, "Sticker sent", t(14, 22, 10)),
        (4, None, "Good night.", t(14, 22, 12)),
    ]
    rows = [{"Z_PK": pk, "ZCHAT": 1, "ZSENDER": s, "ZTIMESTAMP": unix_ms(w), "ZID": f"60000000000000{pk:04d}", "ZTEXT": x, "ZCONTENTTYPE": 0}
            for pk, s, x, w in msgs]
    sqlite_db("jp.naver.line", f"private/var/mobile/Containers/Shared/AppGroup/{UUID1}/Library/Application Support/PrivateStore/"
              "P_u0000000000000000000000000000000a/Messages/Line.sqlite", DDL, {"ZUSER": users, "ZMESSAGE": rows})
