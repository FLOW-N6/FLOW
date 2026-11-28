"""DuckDuckGo (iOS) fixture: Library/Application Support/History.sqlite (Core Data)
as read by iLEAPP scripts/artifacts/duckduckgo.py (MIT)."""

from seedlib import UUID1, cocoa, sqlite_db, t

PACKAGES = ["com.duckduckgo.mobile.ios"]

DDL = """
CREATE TABLE ZBROWSINGHISTORYENTRYMANAGEDOBJECT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZFAILEDTOLOAD INTEGER,
  ZNUMBEROFTOTALVISITS INTEGER, ZNUMBEROFTRACKERSBLOCKED INTEGER, ZCOOKIEPOPUPBLOCKED INTEGER, ZLASTVISIT TIMESTAMP,
  ZBLOCKEDTRACKINGENTITIES VARCHAR, ZIDENTIFIER BLOB, ZTITLE VARCHAR, ZTRACKERSFOUND INTEGER, ZURL BLOB);
CREATE TABLE ZTABHISTORYMANAGEDOBJECT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZTABID VARCHAR);
CREATE TABLE ZPAGEVISITMANAGEDOBJECT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZHISTORYENTRY INTEGER,
  ZTABHISTORY INTEGER, ZDATE TIMESTAMP);
"""


def generate() -> None:
    entries = [
        (1, "https://duckduckgo.com/?q=tide+tables", "tide tables at DuckDuckGo", 2, 0, t(28, 7, 10)),
        (2, "https://www.example.org/ferries", "Ferry schedule", 1, 3, t(28, 7, 12)),
        (3, "https://blog.example.net/kites", "Kite building", 1, 5, t(29, 21, 0)),
    ]
    hist = [{"Z_PK": pk, "Z_ENT": 1, "ZFAILEDTOLOAD": 0, "ZNUMBEROFTOTALVISITS": n, "ZNUMBEROFTRACKERSBLOCKED": b,
             "ZCOOKIEPOPUPBLOCKED": 0, "ZLASTVISIT": cocoa(w), "ZTITLE": ti, "ZTRACKERSFOUND": 1 if b else 0, "ZURL": u}
            for pk, u, ti, n, b, w in entries]
    visits = [{"Z_PK": i + 1, "ZHISTORYENTRY": e, "ZTABHISTORY": 1, "ZDATE": cocoa(w)}
              for i, (e, w) in enumerate([(1, t(28, 6, 55)), (1, t(28, 7, 10)), (2, t(28, 7, 12)), (3, t(29, 21, 0))])]
    sqlite_db("com.duckduckgo.mobile.ios", f"private/var/mobile/Containers/Data/Application/{UUID1}/Library/Application Support/History.sqlite",
              DDL, {"ZBROWSINGHISTORYENTRYMANAGEDOBJECT": hist,
                    "ZTABHISTORYMANAGEDOBJECT": [{"Z_PK": 1, "ZTABID": "00000000-0000-4000-8000-000000000c01"}],
                    "ZPAGEVISITMANAGEDOBJECT": visits})
