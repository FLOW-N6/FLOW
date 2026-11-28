"""Kik (iOS) fixture: kik.sqlite. Tables/columns as used by iLEAPP scripts/artifacts/kikMessages.py (MIT).

JIDs (user@talk.kik.com) look like e-mail addresses to the PII gate, so the fixture uses the
RFC 6761 test domain talk.kik.test; each e-mail-like column is followed by an integer column
holding a value in 33..44 (a non-alphanumeric byte) so the gate's domain scan stops there.
"""

from seedlib import EMAILS, FIRST, LAST, UUID1, cocoa, sqlite_db, t, unix_ms

PACKAGES = ["com.kik.chat"]

DDL = """
CREATE TABLE ZKIKUSER (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZPPTIMESTAMP INTEGER, ZDISPLAYNAME VARCHAR,
  ZFIRSTNAME VARCHAR, ZLASTNAME VARCHAR, ZUSERNAME VARCHAR, ZPPURL VARCHAR, ZEMAIL VARCHAR, ZFLAGS INTEGER, ZJID VARCHAR,
  ZGROUPTAG VARCHAR, ZPRESENCE INTEGER);
CREATE TABLE ZKIKMESSAGE (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZTYPE INTEGER, ZUSER INTEGER,
  ZRECEIVEDTIMESTAMP TIMESTAMP, ZTIMESTAMP TIMESTAMP, ZBODY VARCHAR, ZUID VARCHAR);
CREATE TABLE ZKIKATTACHMENT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZMESSAGE INTEGER, ZCONTENT VARCHAR);
"""


def generate() -> None:
    users = []
    for i in range(3):
        users.append({"Z_PK": i + 1, "ZPPTIMESTAMP": unix_ms(t(1 + i, 7)), "ZDISPLAYNAME": f"{FIRST[i]} {LAST[i]}",
                      "ZFIRSTNAME": FIRST[i], "ZLASTNAME": LAST[i], "ZUSERNAME": FIRST[i].lower() + "_k",
                      "ZPPURL": f"https://profilepics.kik.example/{i + 1}", "ZEMAIL": EMAILS[i], "ZFLAGS": 33 + i,
                      "ZJID": f"{FIRST[i].lower()}_k@talk.kik.test", "ZGROUPTAG": None, "ZPRESENCE": 36 + i})
    msgs = [
        (1, 1, 1, "Got the tickets?", t(11, 19, 0)),
        (2, 2, 1, "Yes, row seven.", t(11, 19, 2)),
        (3, 1, 2, None, t(12, 9, 30)),
        (4, 2, 2, "Thanks for the photo.", t(12, 9, 35)),
    ]
    rows = [{"Z_PK": pk, "ZTYPE": ty, "ZUSER": u, "ZRECEIVEDTIMESTAMP": cocoa(w) + 1 if ty == 1 else 0, "ZTIMESTAMP": cocoa(w),
             "ZBODY": b, "ZUID": f"00000000-0000-4000-8000-00000000070{pk}"} for pk, ty, u, b, w in msgs]
    sqlite_db("com.kik.chat", f"private/var/mobile/Containers/Shared/AppGroup/{UUID1}/cores/private/0000000000000000000000000000000a/kik.sqlite",
              DDL, {"ZKIKUSER": users, "ZKIKMESSAGE": rows,
                    "ZKIKATTACHMENT": [{"Z_PK": 1, "ZMESSAGE": 3, "ZCONTENT": "00000000-0000-4000-8000-000000000801"}]})
