"""Reminders store fixture (ZREMCDREMINDER layout). Columns as used by iLEAPP reminders.py (MIT)."""

from seedlib import UUID1, cocoa, sqlite_db, t

PACKAGES = ["com.apple.reminders"]

DDL = """
CREATE TABLE ZREMCDREMINDER (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZCOMPLETED INTEGER, ZFLAGGED INTEGER,
  ZMARKEDFORDELETION INTEGER, ZCOMPLETIONDATE TIMESTAMP, ZCREATIONDATE TIMESTAMP, ZDUEDATE TIMESTAMP, ZLASTMODIFIEDDATE TIMESTAMP,
  ZNOTES VARCHAR, ZTITLE VARCHAR);
"""


def generate() -> None:
    rows = [
        {"Z_PK": 1, "ZCOMPLETED": 1, "ZFLAGGED": 0, "ZMARKEDFORDELETION": 0, "ZCOMPLETIONDATE": cocoa(t(12, 17, month=4)),
         "ZCREATIONDATE": cocoa(t(12, 8, month=4)), "ZDUEDATE": cocoa(t(12, 18, month=4)), "ZLASTMODIFIEDDATE": cocoa(t(12, 17, month=4)),
         "ZNOTES": None, "ZTITLE": "Oil the lantern hinge"},
        {"Z_PK": 2, "ZCOMPLETED": 0, "ZFLAGGED": 1, "ZMARKEDFORDELETION": 0, "ZCOMPLETIONDATE": None,
         "ZCREATIONDATE": cocoa(t(13, 8, month=4)), "ZDUEDATE": cocoa(t(20, 9, month=4)), "ZLASTMODIFIEDDATE": cocoa(t(13, 8, month=4)),
         "ZNOTES": "ask at the chandlery", "ZTITLE": "Buy rope"},
        {"Z_PK": 3, "ZCOMPLETED": 0, "ZFLAGGED": 0, "ZMARKEDFORDELETION": 1, "ZCOMPLETIONDATE": None,
         "ZCREATIONDATE": cocoa(t(14, 8, month=4)), "ZDUEDATE": None, "ZLASTMODIFIEDDATE": cocoa(t(15, 8, month=4)),
         "ZNOTES": None, "ZTITLE": "Old chart swap"},
    ]
    for r in rows:
        r.update({"Z_ENT": 30, "Z_OPT": 1})
    sqlite_db("com.apple.reminders", f"private/var/mobile/Library/Reminders/Container_v1/Stores/Data-{UUID1}.sqlite", DDL,
              {"ZREMCDREMINDER": rows})
