"""Seed fixtures for org.mozilla.firefox (Firefox for Android, "Fenix").

places.sqlite: application-services Places schema, reduced to the columns ALEAPP firefox.py reads
(moz_places, moz_historyvisits, moz_bookmarks, moz_places_metadata_search_queries); times in
milliseconds (ALEAPP firefox.py:10-12, 136-142).
cookies.sqlite / formhistory.sqlite in files/mozilla/<profile>.default (ALEAPP firefoxCookies.py:11,
firefoxFormHistory.py:11); moz_cookies after Plaso firefox_cookies.py; lastAccessed/creationTime and
firstUsed/lastUsed in microseconds, expiry in seconds (schema < 16) or milliseconds (schema >= 16).
mozac_downloads_database after ALEAPP firefoxDownloads.py:44-59 (created_at in milliseconds).
All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms, unix_s, unix_us

PKG = "org.mozilla.firefox"
BASE = "data/data/org.mozilla.firefox"
PROFILE = f"{BASE}/files/mozilla/x7t3k2qa.default"

PLACES_SCHEMA = """
CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url LONGVARCHAR NOT NULL, title LONGVARCHAR,
  url_hash INTEGER NOT NULL DEFAULT 0, description TEXT, preview_image_url TEXT, frecency INTEGER NOT NULL DEFAULT -1,
  visit_count_local INTEGER NOT NULL DEFAULT 0, visit_count_remote INTEGER NOT NULL DEFAULT 0,
  last_visit_date_local INTEGER NOT NULL DEFAULT 0, last_visit_date_remote INTEGER NOT NULL DEFAULT 0,
  hidden INTEGER DEFAULT 0 NOT NULL, typed INTEGER DEFAULT 0 NOT NULL, guid TEXT NOT NULL UNIQUE,
  foreign_count INTEGER DEFAULT 0 NOT NULL, sync_status INTEGER NOT NULL DEFAULT 1,
  sync_change_counter INTEGER NOT NULL DEFAULT 0);
CREATE TABLE moz_historyvisits (id INTEGER PRIMARY KEY, is_local INTEGER NOT NULL, from_visit INTEGER,
  place_id INTEGER NOT NULL, visit_date INTEGER NOT NULL, visit_type INTEGER NOT NULL,
  FOREIGN KEY(place_id) REFERENCES moz_places(id) ON DELETE CASCADE);
CREATE TABLE moz_bookmarks (id INTEGER PRIMARY KEY, fk INTEGER DEFAULT NULL, type INTEGER NOT NULL,
  parent INTEGER, position INTEGER NOT NULL, title TEXT, dateAdded INTEGER NOT NULL DEFAULT 0,
  lastModified INTEGER NOT NULL DEFAULT 0, guid TEXT NOT NULL UNIQUE, syncStatus INTEGER NOT NULL DEFAULT 0,
  syncChangeCounter INTEGER NOT NULL DEFAULT 1);
CREATE TABLE moz_places_metadata_search_queries (id INTEGER PRIMARY KEY, term TEXT NOT NULL UNIQUE);
"""

COOKIES_SCHEMA = """
CREATE TABLE moz_cookies (id INTEGER PRIMARY KEY, originAttributes TEXT NOT NULL DEFAULT '', name TEXT,
  value TEXT, host TEXT, path TEXT, expiry INTEGER, lastAccessed INTEGER, creationTime INTEGER,
  isSecure INTEGER, isHttpOnly INTEGER, inBrowserElement INTEGER DEFAULT 0, sameSite INTEGER DEFAULT 0,
  schemeMap INTEGER DEFAULT 0, isPartitionedAttributeSet INTEGER DEFAULT 0,
  CONSTRAINT moz_uniqueid UNIQUE (name, host, path, originAttributes));
PRAGMA user_version = 16;
"""

FORMHISTORY_SCHEMA = """
CREATE TABLE moz_formhistory (id INTEGER PRIMARY KEY, fieldname TEXT NOT NULL, value TEXT NOT NULL,
  timesUsed INTEGER, firstUsed INTEGER, lastUsed INTEGER, guid TEXT);
"""

DOWNLOADS_SCHEMA = """
CREATE TABLE downloads (id TEXT NOT NULL PRIMARY KEY, url TEXT NOT NULL, file_name TEXT, content_type TEXT,
  content_length INTEGER, status INTEGER NOT NULL, destination_directory TEXT NOT NULL,
  created_at INTEGER NOT NULL, is_private INTEGER NOT NULL DEFAULT 0);
"""


def main() -> None:
    places = [
        dict(id=1, url="https://www.example.org/lanterns/", title="Lantern workshop", visit_count_local=2,
             last_visit_date_local=unix_ms(5, 4, 10, 2), frecency=200, guid="fxPlace00001"),
        dict(id=2, url="https://news.example.net/2026/05/quay-market", title="Quay market opens", visit_count_local=1,
             last_visit_date_local=unix_ms(5, 6, 18, 30), frecency=100, guid="fxPlace00002"),
        dict(id=3, url="https://tides.example.com/testport", title="Tide tables", visit_count_local=1,
             last_visit_date_local=unix_ms(5, 7, 6, 45), frecency=100, guid="fxPlace00003", typed=1),
        dict(id=4, url="https://www.example.org/bookmarked-only", title="Saved for later", visit_count_local=0,
             last_visit_date_local=0, frecency=0, guid="fxPlace00004", foreign_count=1),
    ]
    visits = [
        dict(id=1, is_local=1, from_visit=0, place_id=1, visit_date=unix_ms(5, 3, 9, 0), visit_type=2),
        dict(id=2, is_local=1, from_visit=1, place_id=1, visit_date=unix_ms(5, 4, 10, 2), visit_type=1),
        dict(id=3, is_local=1, from_visit=0, place_id=2, visit_date=unix_ms(5, 6, 18, 30), visit_type=1),
        dict(id=4, is_local=1, from_visit=0, place_id=3, visit_date=unix_ms(5, 7, 6, 45), visit_type=2),
    ]
    bookmarks = [
        dict(id=1, fk=None, type=2, parent=None, position=0, title="root", dateAdded=unix_ms(1, 10),
             lastModified=unix_ms(1, 10), guid="root________"),
        dict(id=2, fk=None, type=2, parent=1, position=0, title="mobile", dateAdded=unix_ms(1, 10),
             lastModified=unix_ms(5, 7, 6, 50), guid="mobile______"),
        dict(id=3, fk=4, type=1, parent=2, position=0, title="Saved for later", dateAdded=unix_ms(5, 5, 20),
             lastModified=unix_ms(5, 5, 20), guid="fxBookmark01"),
        dict(id=4, fk=3, type=1, parent=2, position=1, title="Tide tables", dateAdded=unix_ms(5, 7, 6, 50),
             lastModified=unix_ms(5, 7, 6, 50), guid="fxBookmark02"),
    ]
    searches = [dict(id=1, term="quay market hours"), dict(id=2, term="testport tides")]
    cookies = [
        dict(id=1, name="sess", value="f00d", host=".example.org", path="/", expiry=unix_ms(11, 4, 10),
             lastAccessed=unix_us(5, 4, 10, 2), creationTime=unix_us(5, 3, 9, 0), isSecure=1, isHttpOnly=1),
        dict(id=2, name="region", value="zz", host="news.example.net", path="/", expiry=unix_ms(12, 1, 0),
             lastAccessed=unix_us(5, 6, 18, 31), creationTime=unix_us(5, 6, 18, 30), isSecure=1, isHttpOnly=0),
        dict(id=3, name="units", value="metric", host="tides.example.com", path="/", expiry=unix_s(9, 1, 0),
             lastAccessed=unix_us(5, 7, 6, 46), creationTime=unix_us(5, 7, 6, 45), isSecure=0, isHttpOnly=0),
    ]
    forms = [
        dict(id=1, fieldname="searchbar-history", value="quay market hours", timesUsed=2,
             firstUsed=unix_us(5, 6, 18, 28), lastUsed=unix_us(5, 6, 18, 29), guid="fxForm000001"),
        dict(id=2, fieldname="city", value="Testport", timesUsed=1,
             firstUsed=unix_us(5, 8, 12), lastUsed=unix_us(5, 8, 12), guid="fxForm000002"),
        dict(id=3, fieldname="nickname", value="lanternfan", timesUsed=3,
             firstUsed=unix_us(4, 1, 9), lastUsed=unix_us(5, 9, 21), guid="fxForm000003"),
    ]
    downloads = [
        dict(id="1b6d0c00-0000-4000-8000-000000000001", url="https://www.example.org/files/lantern-manual.pdf",
             file_name="lantern-manual.pdf", content_type="application/pdf", content_length=482113, status=6,
             destination_directory="/storage/emulated/0/Download", created_at=unix_ms(5, 4, 10, 5)),
        dict(id="1b6d0c00-0000-4000-8000-000000000002", url="https://tides.example.com/export/testport.csv",
             file_name="testport.csv", content_type="text/csv", content_length=2048, status=5,
             destination_directory="/storage/emulated/0/Download", created_at=unix_ms(5, 7, 6, 48)),
        dict(id="1b6d0c00-0000-4000-8000-000000000003", url="https://news.example.net/media/market.jpg",
             file_name="market.jpg", content_type="image/jpeg", content_length=91234, status=6,
             destination_directory="/storage/emulated/0/Download", created_at=unix_ms(5, 6, 18, 33)),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/files/places.sqlite", PLACES_SCHEMA, {
            "moz_places": places, "moz_historyvisits": visits, "moz_bookmarks": bookmarks,
            "moz_places_metadata_search_queries": searches}),
        sqlite_fixture(PKG, f"{PROFILE}/cookies.sqlite", COOKIES_SCHEMA, {"moz_cookies": cookies}),
        sqlite_fixture(PKG, f"{PROFILE}/formhistory.sqlite", FORMHISTORY_SCHEMA, {"moz_formhistory": forms}),
        sqlite_fixture(PKG, f"{BASE}/databases/mozac_downloads_database", DOWNLOADS_SCHEMA, {"downloads": downloads}),
    ])


if __name__ == "__main__":
    main()
