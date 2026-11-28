"""macOS knowledgeC.db seed fixtures (system and per-user). Columns: Plaso plaso/parsers/sqlite_plugins/macos_knowledgec.py
lines 76-98 (query, required columns)."""

from seedlib import cocoa, sqlite_db, t

PACKAGES = ["com.apple.knowledge-agent"]

DDL = """
CREATE TABLE ZOBJECT ( Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZUUID VARCHAR, ZSTRUCTUREDMETADATA INTEGER,
  ZSTARTDATE TIMESTAMP, ZENDDATE TIMESTAMP, ZCREATIONDATE TIMESTAMP, ZSTREAMNAME VARCHAR, ZVALUESTRING VARCHAR, ZVALUEINTEGER INTEGER );
CREATE TABLE ZSTRUCTUREDMETADATA ( Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, Z_DKSAFARIHISTORYMETADATAKEY__TITLE VARCHAR );
"""


def _db(path: str, day: int) -> None:
    objs = [
        (1, None, t(day, 9, 0), t(day, 9, 25), "/app/usage", "com.apple.Safari"),
        (2, 1, t(day, 9, 5), t(day, 9, 5), "/safari/history", "https://www.example.org/lanterns"),
        (3, None, t(day, 9, 30), t(day, 10, 0), "/app/usage", "com.apple.Terminal"),
        (4, None, t(day, 10, 1), t(day, 10, 1), "/display/isBacklit", None),
    ]
    sqlite_db("com.apple.knowledge-agent", path, DDL, {
        "ZSTRUCTUREDMETADATA": [{"Z_PK": 1, "Z_ENT": 9, "Z_OPT": 1, "Z_DKSAFARIHISTORYMETADATAKEY__TITLE": "Lanterns of the North"}],
        "ZOBJECT": [{"Z_PK": pk, "Z_ENT": 11, "Z_OPT": 1, "ZUUID": f"00000000-0000-4000-8000-0000000c{pk:04d}", "ZSTRUCTUREDMETADATA": sm,
                     "ZSTARTDATE": cocoa(s), "ZENDDATE": cocoa(e), "ZCREATIONDATE": cocoa(e) + 1, "ZSTREAMNAME": st,
                     "ZVALUESTRING": v, "ZVALUEINTEGER": 1 if v is None else None} for pk, sm, s, e, st, v in objs],
    })


def generate() -> None:
    _db("private/var/db/CoreDuet/Knowledge/knowledgeC.db", 17)
    _db("Users/quorvin/Library/Application Support/Knowledge/knowledgeC.db", 18)
