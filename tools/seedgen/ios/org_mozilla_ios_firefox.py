"""Firefox for iOS fixture: profile.profile/places.db (Mozilla places schema subset)
as read by iLEAPP scripts/artifacts/firefoxIOS.py (MIT). Times are Unix milliseconds."""

from seedlib import UUID1, sqlite_db, t, unix_ms

PACKAGES = ["org.mozilla.ios.Firefox"]

DDL = """
CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT NOT NULL, title TEXT, frecency INTEGER NOT NULL DEFAULT -1,
  visit_count_local INTEGER NOT NULL DEFAULT 0, visit_count_remote INTEGER NOT NULL DEFAULT 0, description TEXT,
  guid TEXT NOT NULL UNIQUE);
CREATE TABLE moz_historyvisits (id INTEGER PRIMARY KEY, is_local INTEGER NOT NULL, from_visit INTEGER, place_id INTEGER NOT NULL,
  visit_date INTEGER NOT NULL, visit_type INTEGER NOT NULL);
CREATE TABLE moz_bookmarks (id INTEGER PRIMARY KEY, fk INTEGER DEFAULT NULL, type INTEGER NOT NULL, parent INTEGER,
  position INTEGER NOT NULL, title TEXT, dateAdded INTEGER NOT NULL DEFAULT 0, lastModified INTEGER NOT NULL DEFAULT 0,
  guid TEXT NOT NULL UNIQUE);
"""


def generate() -> None:
    places = [
        {"id": 1, "url": "https://www.example.org/garden", "title": "Garden notes", "frecency": 120, "visit_count_local": 2, "guid": "AAAAAAAAAAA1"},
        {"id": 2, "url": "https://news.example.com/tides", "title": "Tide tables", "frecency": 80, "visit_count_local": 1, "guid": "AAAAAAAAAAA2"},
        {"id": 3, "url": "https://shop.example.net/kites", "title": "Kites", "frecency": 40, "visit_count_local": 1, "guid": "AAAAAAAAAAA3"},
    ]
    visits = [{"id": i + 1, "is_local": 1, "from_visit": None, "place_id": p, "visit_date": unix_ms(w), "visit_type": 1}
              for i, (p, w) in enumerate([(1, t(25, 8)), (1, t(25, 9)), (2, t(26, 12)), (3, t(27, 20))])]
    bms = [
        {"id": 1, "fk": None, "type": 2, "parent": 0, "position": 0, "title": "root", "dateAdded": unix_ms(t(1, 0)), "lastModified": unix_ms(t(1, 0)), "guid": "root________"},
        {"id": 2, "fk": None, "type": 2, "parent": 1, "position": 0, "title": "mobile", "dateAdded": unix_ms(t(1, 0)), "lastModified": unix_ms(t(1, 0)), "guid": "mobile______"},
        {"id": 3, "fk": 1, "type": 1, "parent": 2, "position": 0, "title": "Garden", "dateAdded": unix_ms(t(25, 8, 1)), "lastModified": unix_ms(t(25, 8, 1)), "guid": "BBBBBBBBBBB3"},
        {"id": 4, "fk": 3, "type": 1, "parent": 2, "position": 1, "title": None, "dateAdded": unix_ms(t(27, 20, 2)), "lastModified": unix_ms(t(27, 20, 2)), "guid": "BBBBBBBBBBB4"},
    ]
    sqlite_db("org.mozilla.ios.Firefox", f"private/var/mobile/Containers/Shared/AppGroup/{UUID1}/profile.profile/places.db", DDL,
              {"moz_places": places, "moz_historyvisits": visits, "moz_bookmarks": bms})
