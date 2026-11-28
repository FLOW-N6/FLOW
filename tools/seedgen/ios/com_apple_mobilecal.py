"""Calendar.sqlitedb fixture. Tables/columns as used by iLEAPP scripts/artifacts/calendarAll.py (MIT)."""

from seedlib import COORDS, EMAILS, NAMES, cocoa, sqlite_db, t

PACKAGES = ["com.apple.mobilecal"]

DDL = """
CREATE TABLE Store (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, type INTEGER);
CREATE TABLE Calendar (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, store_id INTEGER, title TEXT, color TEXT, owner_identity_id INTEGER);
CREATE TABLE Location (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT, address TEXT, latitude REAL, longitude REAL, item_owner_id INTEGER);
CREATE TABLE Identity (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, display_name TEXT, address TEXT);
CREATE TABLE Participant (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, entity_type INTEGER, owner_id INTEGER, identity_id INTEGER, email TEXT, phone_number TEXT);
CREATE TABLE CalendarItem (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, summary TEXT, location_id INTEGER, description TEXT,
  start_date REAL, start_tz TEXT, end_date REAL, calendar_id INTEGER, organizer_id INTEGER, has_attendees INTEGER,
  creation_date REAL, last_modified REAL, calendar_scale TEXT);
"""


def generate() -> None:
    items = [
        ("Harbour fair planning", 1, t(10, 9), t(10, 10), "UTC", None),
        ("Lantern repair", 2, t(11, 14), t(11, 15, 30), "UTC", 1),
        ("Map exchange", None, t(12, 18), t(12, 20), "_float", None),
    ]
    rows = []
    for i, (summary, loc, s, e, tz, org) in enumerate(items, 1):
        rows.append({"ROWID": i, "summary": summary, "location_id": loc, "description": "bring the brass compass" if i == 1 else None,
                     "start_date": cocoa(s), "start_tz": tz, "end_date": cocoa(e), "calendar_id": 1, "organizer_id": org,
                     "has_attendees": 1 if org else 0, "creation_date": cocoa(t(1, 8)), "last_modified": cocoa(t(2, 8)),
                     "calendar_scale": None})
    sqlite_db("com.apple.mobilecal", "private/var/mobile/Library/Calendar/Calendar.sqlitedb", DDL, {
        "Store": [{"ROWID": 1, "name": "Default", "type": 0}],
        "Calendar": [{"ROWID": 1, "store_id": 1, "title": "Home", "color": "#1BADF8", "owner_identity_id": None}],
        "Location": [
            {"ROWID": 1, "title": "Boathouse", "address": "1 Quay Lane, Lumen Bay", "latitude": COORDS[0][0], "longitude": COORDS[0][1], "item_owner_id": 1},
            {"ROWID": 2, "title": "Workshop", "address": "7 Anvil Row, Lumen Bay", "latitude": COORDS[1][0], "longitude": COORDS[1][1], "item_owner_id": 2},
        ],
        "Identity": [{"ROWID": 1, "display_name": NAMES[1], "address": f"mailto:{EMAILS[1]}"}],
        "Participant": [{"ROWID": 1, "entity_type": 8, "owner_id": 2, "identity_id": 1, "email": EMAILS[1], "phone_number": None}],
        "CalendarItem": rows,
    })
