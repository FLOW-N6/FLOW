"""macOS QuarantineEventsV2 seed fixture. Schema: Plaso plaso/parsers/sqlite_plugins/ls_quarantine.py lines 68-80."""

from seedlib import EMAILS, cocoa, sqlite_db, t

PACKAGES = ["com.apple.LaunchServices"]

DDL = """
CREATE TABLE LSQuarantineEvent ( LSQuarantineEventIdentifier TEXT PRIMARY KEY NOT NULL, LSQuarantineTimeStamp REAL,
  LSQuarantineAgentBundleIdentifier TEXT, LSQuarantineAgentName TEXT, LSQuarantineDataURLString TEXT, LSQuarantineSenderName TEXT,
  LSQuarantineSenderAddress TEXT, LSQuarantineTypeNumber INTEGER, LSQuarantineOriginTitle TEXT, LSQuarantineOriginURLString TEXT,
  LSQuarantineOriginAlias BLOB );
"""


def generate() -> None:
    rows = [
        ("00000000-0000-4000-8000-00000000f001", t(11, 9, 0), "com.apple.Safari", "Safari", "https://files.example.net/catalog.pdf", None, None, 0, "Catalog", "https://shop.example.net/item/42"),
        ("00000000-0000-4000-8000-00000000f002", t(11, 9, 30), "com.google.Chrome", "Google Chrome", "https://www.example.org/tool.dmg", None, None, 0, None, "https://www.example.org/tools"),
        ("00000000-0000-4000-8000-00000000f003", t(12, 13, 0), "com.apple.mail", "Mail", None, "Ylsabet Morrowind", EMAILS[1], 3, None, None),
    ]
    sqlite_db("com.apple.LaunchServices", "Users/quorvin/Library/Preferences/com.apple.LaunchServices.QuarantineEventsV2", DDL, {"LSQuarantineEvent": [
        {"LSQuarantineEventIdentifier": i, "LSQuarantineTimeStamp": cocoa(w), "LSQuarantineAgentBundleIdentifier": b, "LSQuarantineAgentName": a,
         "LSQuarantineDataURLString": d, "LSQuarantineSenderName": sn, "LSQuarantineSenderAddress": sa, "LSQuarantineTypeNumber": tn,
         "LSQuarantineOriginTitle": ot, "LSQuarantineOriginURLString": ou, "LSQuarantineOriginAlias": None}
        for i, w, b, a, d, sn, sa, tn, ot, ou in rows]})
