"""CloudRecordings.db fixture (Voice Memos). Columns as used by iLEAPP voiceRecordings.py (MIT)."""

from seedlib import cocoa, sqlite_db, t

PACKAGES = ["com.apple.VoiceMemos"]

DDL = """
CREATE TABLE ZCLOUDRECORDING (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZDATE TIMESTAMP, ZDURATION FLOAT,
  ZCUSTOMLABELFORSORTING VARCHAR, ZPATH VARCHAR, ZUNIQUEID VARCHAR);
"""


def generate() -> None:
    rows = [
        {"Z_PK": i, "Z_ENT": 1, "Z_OPT": 1, "ZDATE": cocoa(t(20 + i, 19, month=4)), "ZDURATION": d, "ZCUSTOMLABELFORSORTING": label,
         "ZPATH": f"20260{4}{20 + i} 190000-0000{i}.m4a" if i != 3 else None, "ZUNIQUEID": f"00000000-0000-4000-8000-00000000070{i}"}
        for i, (d, label) in enumerate(((14.2, "Harbour Lane"), (62.0, "Workshop idea"), (5.5, "New Recording 3")), 1)
    ]
    sqlite_db("com.apple.VoiceMemos",
              "private/var/mobile/Library/Application Support/com.apple.voicememod/Recordings/CloudRecordings.db", DDL,
              {"ZCLOUDRECORDING": rows})
