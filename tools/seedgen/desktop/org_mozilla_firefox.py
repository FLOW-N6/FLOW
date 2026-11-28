"""Firefox places.sqlite / cookies.sqlite seed fixtures (Windows, macOS, Linux profiles).

Schemas follow Plaso plaso/parsers/sqlite_plugins/firefox_history.py (V25 schema, lines 263-300),
firefox_downloads.py (lines 226-246) and firefox_cookies.py (lines 222-230).
"""

import json

from seedlib import t, unix, unix_ms, unix_us, sqlite_db

PACKAGES = ["org.mozilla.firefox"]

PLACES_DDL = """
CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url LONGVARCHAR, title LONGVARCHAR, rev_host LONGVARCHAR,
  visit_count INTEGER DEFAULT 0, hidden INTEGER DEFAULT 0 NOT NULL, typed INTEGER DEFAULT 0 NOT NULL,
  frecency INTEGER DEFAULT -1 NOT NULL, last_visit_date INTEGER, guid TEXT, foreign_count INTEGER DEFAULT 0 NOT NULL,
  url_hash INTEGER DEFAULT 0 NOT NULL, description TEXT, preview_image_url TEXT, origin_id INTEGER);
CREATE TABLE moz_historyvisits (id INTEGER PRIMARY KEY, from_visit INTEGER, place_id INTEGER, visit_date INTEGER,
  visit_type INTEGER, session INTEGER, source INTEGER DEFAULT 0 NOT NULL, triggeringPlaceId INTEGER);
CREATE TABLE moz_bookmarks (id INTEGER PRIMARY KEY, type INTEGER, fk INTEGER DEFAULT NULL, parent INTEGER, position INTEGER,
  title LONGVARCHAR, keyword_id INTEGER, folder_type TEXT, dateAdded INTEGER, lastModified INTEGER, guid TEXT,
  syncStatus INTEGER NOT NULL DEFAULT 0, syncChangeCounter INTEGER NOT NULL DEFAULT 1);
CREATE TABLE moz_anno_attributes (id INTEGER PRIMARY KEY, name VARCHAR(32) UNIQUE NOT NULL);
CREATE TABLE moz_annos (id INTEGER PRIMARY KEY, place_id INTEGER NOT NULL, anno_attribute_id INTEGER, content LONGVARCHAR,
  flags INTEGER DEFAULT 0, expiration INTEGER DEFAULT 0, type INTEGER DEFAULT 0, dateAdded INTEGER DEFAULT 0,
  lastModified INTEGER DEFAULT 0);
"""

COOKIES_DDL = """
CREATE TABLE moz_cookies (id INTEGER PRIMARY KEY, originAttributes TEXT NOT NULL DEFAULT '', name TEXT, value TEXT, host TEXT,
  path TEXT, expiry INTEGER, lastAccessed INTEGER, creationTime INTEGER, isSecure INTEGER, isHttpOnly INTEGER,
  inBrowserElement INTEGER DEFAULT 0, sameSite INTEGER DEFAULT 0, rawSameSite INTEGER DEFAULT 0, schemeMap INTEGER DEFAULT 0,
  CONSTRAINT moz_uniqueid UNIQUE (name, host, path, originAttributes));
"""


def _build(prof: str, dl_dir_uri: str) -> None:
    pages = [
        (1, "https://www.example.org/lanterns", "Lanterns of the North", "gro.elpmaxe.www.", 2, 1, t(7, 14, 0)),
        (2, "https://shop.example.net/item/42", "Brass lantern, item 42", "ten.elpmaxe.pohs.", 1, 0, t(7, 14, 3)),
        (3, "https://files.example.net/catalog.pdf", "catalog.pdf", "ten.elpmaxe.selif.", 1, 0, t(7, 14, 4)),
        (4, "https://www.example.com/tides", "Tide tables", "moc.elpmaxe.www.", 1, 0, t(8, 7, 45)),
        (5, "https://search.example.com/search?q=tide+tables", "tide tables - Search", "moc.elpmaxe.hcraes.", 1, 0, t(8, 7, 40)),
    ]
    places = [{"id": i, "url": u, "title": ti, "rev_host": rh, "visit_count": vc, "hidden": 0, "typed": ty, "frecency": 100,
               "last_visit_date": unix_us(w), "guid": f"plc{i:09d}", "foreign_count": 0, "url_hash": 0} for i, u, ti, rh, vc, ty, w in pages]
    visits = [
        {"id": 1, "from_visit": 0, "place_id": 1, "visit_date": unix_us(t(7, 14, 0)), "visit_type": 2, "session": 0},
        {"id": 2, "from_visit": 1, "place_id": 2, "visit_date": unix_us(t(7, 14, 3)), "visit_type": 1, "session": 0},
        {"id": 3, "from_visit": 2, "place_id": 3, "visit_date": unix_us(t(7, 14, 4)), "visit_type": 7, "session": 0},
        {"id": 4, "from_visit": 0, "place_id": 4, "visit_date": unix_us(t(8, 7, 45)), "visit_type": 1, "session": 0},
        {"id": 5, "from_visit": 0, "place_id": 1, "visit_date": unix_us(t(8, 8, 0)), "visit_type": 3, "session": 0},
        {"id": 6, "from_visit": 0, "place_id": 5, "visit_date": unix_us(t(8, 7, 40)), "visit_type": 1, "session": 0},
    ]
    bm = [
        {"id": 1, "type": 2, "fk": None, "parent": 0, "position": 0, "title": "", "dateAdded": unix_us(t(1, 8)), "lastModified": unix_us(t(1, 8)), "guid": "root________"},
        {"id": 2, "type": 2, "fk": None, "parent": 1, "position": 0, "title": "menu", "dateAdded": unix_us(t(1, 8)), "lastModified": unix_us(t(7, 14, 1)), "guid": "menu________"},
        {"id": 3, "type": 2, "fk": None, "parent": 1, "position": 1, "title": "toolbar", "dateAdded": unix_us(t(1, 8)), "lastModified": unix_us(t(8, 7, 46)), "guid": "toolbar_____"},
        {"id": 4, "type": 1, "fk": 1, "parent": 3, "position": 0, "title": "Lanterns", "dateAdded": unix_us(t(7, 14, 1)), "lastModified": unix_us(t(7, 14, 1)), "guid": "bmk000000004"},
        {"id": 5, "type": 1, "fk": 4, "parent": 2, "position": 0, "title": "Tides", "dateAdded": unix_us(t(8, 7, 46)), "lastModified": unix_us(t(8, 7, 50)), "guid": "bmk000000005"},
        {"id": 6, "type": 3, "fk": None, "parent": 2, "position": 1, "title": "", "dateAdded": unix_us(t(8, 7, 47)), "lastModified": unix_us(t(8, 7, 47)), "guid": "sep000000006"},
    ]
    attrs = [{"id": 1, "name": "downloads/destinationFileURI"}, {"id": 2, "name": "downloads/metaData"}]
    meta = json.dumps({"state": 1, "deleted": False, "endTime": unix_ms(t(7, 14, 5)), "fileSize": 20480}, separators=(",", ":"))
    annos = [
        {"id": 1, "place_id": 3, "anno_attribute_id": 1, "content": dl_dir_uri + "catalog.pdf", "flags": 0, "expiration": 4,
         "type": 3, "dateAdded": unix_us(t(7, 14, 4)), "lastModified": unix_us(t(7, 14, 4))},
        {"id": 2, "place_id": 3, "anno_attribute_id": 2, "content": meta, "flags": 0, "expiration": 4,
         "type": 3, "dateAdded": unix_us(t(7, 14, 5)), "lastModified": unix_us(t(7, 14, 5))},
    ]
    sqlite_db("org.mozilla.firefox", f"{prof}/places.sqlite", PLACES_DDL,
              {"moz_places": places, "moz_historyvisits": visits, "moz_bookmarks": bm, "moz_anno_attributes": attrs, "moz_annos": annos})
    cookies = [
        {"id": 1, "originAttributes": "", "name": "session", "value": "0a1b2c", "host": ".example.org", "path": "/",
         "expiry": unix(t(30, 0)), "lastAccessed": unix_us(t(8, 8, 0)), "creationTime": unix_us(t(7, 14, 0)), "isSecure": 1, "isHttpOnly": 1},
        {"id": 2, "originAttributes": "", "name": "cart", "value": "3", "host": "shop.example.net", "path": "/",
         "expiry": unix(t(14, 0, month=4)), "lastAccessed": unix_us(t(7, 14, 3)), "creationTime": unix_us(t(7, 14, 3)), "isSecure": 1, "isHttpOnly": 0},
        {"id": 3, "originAttributes": "", "name": "lang", "value": "zz", "host": "www.example.com", "path": "/tides",
         "expiry": unix(t(1, 0, month=9)), "lastAccessed": unix_us(t(8, 7, 45)), "creationTime": unix_us(t(8, 7, 45)), "isSecure": 0, "isHttpOnly": 0},
    ]
    sqlite_db("org.mozilla.firefox", f"{prof}/cookies.sqlite", COOKIES_DDL, {"moz_cookies": cookies})


def generate() -> None:
    _build("Users/quorvin/AppData/Roaming/Mozilla/Firefox/Profiles/q1w2e3r4.default-release", "file:///C:/Users/quorvin/Downloads/")
    _build("Users/quorvin/Library/Application Support/Firefox/Profiles/q1w2e3r4.default-release", "file:///Users/quorvin/Downloads/")
    _build("home/quorvin/.mozilla/firefox/q1w2e3r4.default-release", "file:///home/quorvin/Downloads/")
